//! The Tools view: a panel beside the device on screen, the mirror of the device list on the left, so the device
//! stays its size between the two (the window widens to make room when it can). Tabs, in order: Import (music,
//! videos and photos, each routed by its kind, with one queue per device that outlives the panel), Files (the media
//! area, apps' documents, the whole file system on a jailbroken device), Apps (every app, iOS's own included), Info
//! (iOS's own values as a developer's table while it runs, the record's facts), Logs (the device's system log and
//! kernel console) and, on a jailbroken device, SSH (a local port to its port 22). The panel's left edge drags to
//! resize it. Behaviour is the model's (media.rs, tools.rs); this only draws it.
use super::{App, Dialog, Page, icons, theme, widgets};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Frame, Margin, Rect, RichText, Sense, Stroke, Ui, vec2,
};
use lighttouch_model::details::{self, Facts, Space, format_bytes};
use lighttouch_model::media::{self, State};
use lighttouch_model::tools::{Forward, Location};
use lighttouch_services::media::Kind;
use std::collections::BTreeSet;
use std::sync::mpsc::{self, Receiver};

/// The panel's width range; its width is the settings' `tools_width`.
const MIN_WIDTH: f32 = 360.0;
const MAX_WIDTH: f32 = 760.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Import,
    Files,
    Apps,
    Info,
    Logs,
    Ssh,
}

impl Tab {
    const ALL: [Tab; 6] = [Tab::Import, Tab::Files, Tab::Apps, Tab::Info, Tab::Logs, Tab::Ssh];

    /// The name kept in the settings (`tools_tab`).
    fn key(self) -> &'static str {
        match self {
            Tab::Import => "import",
            Tab::Files => "files",
            Tab::Apps => "apps",
            Tab::Info => "info",
            Tab::Logs => "logs",
            Tab::Ssh => "ssh",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogView {
    Device,
    Kernel,
}

/// The record's facts for Info (read once per device), its space measured in the background.
struct RecordFacts {
    id: String,
    facts: Facts,
    space: Option<Space>,
    measuring: Option<Receiver<Space>>,
}

pub struct ToolsUi {
    pub open: bool,
    pub tab: Tab,
    /// The tab last shown was read from the settings (once, at the first frame the panel draws).
    tab_restored: bool,
    /// Open at this tab at the next frame, as the Tools button does (devshot).
    pub pending: Option<Tab>,
    /// How much wider opening the panel made the window, to give back on closing.
    widened: f32,
    record: Option<RecordFacts>,
    selected: BTreeSet<String>,
    /// (old name, name being typed), edited in its row.
    renaming: Option<(String, String)>,
    /// The rename field takes the keyboard at its first frame.
    focus_rename: bool,
    new_folder: Option<String>,
    /// (the row asked on, the names to delete) while its row asks to confirm.
    confirm_delete: Option<(String, Vec<String>)>,
    /// The Legacy Store's installed list the Apps tab last saw: when it changes (an install, a removal), the tab
    /// lists the device's apps again.
    apps_seen: Option<Vec<String>>,
    log_view: LogView,
    /// The log's filter, typed in the search field the magnifier opens (closing it clears the filter).
    log_filter: String,
    log_search: bool,
    focus_search: bool,
    ssh_port: String,
}

impl Default for ToolsUi {
    fn default() -> Self {
        Self {
            open: false,
            tab: Tab::Import,
            tab_restored: false,
            pending: None,
            widened: 0.0,
            record: None,
            selected: BTreeSet::new(),
            renaming: None,
            focus_rename: false,
            new_folder: None,
            confirm_delete: None,
            apps_seen: None,
            log_view: LogView::Device,
            log_filter: String::new(),
            log_search: false,
            focus_search: false,
            ssh_port: "2222".into(),
        }
    }
}

/// Open the panel at `tab` (or close it when it shows that tab already).
pub fn toggle(app: &mut App, ctx: &egui::Context, tab: Option<Tab>) {
    let open = !app.tools.open || tab.is_some_and(|t| t != app.tools.tab);
    if let Some(tab) = tab {
        app.tools.tab = tab;
    }
    if open == app.tools.open {
        return;
    }
    app.tools.open = open;
    app.page = Page::Device;
    // Widen the window by the panel when there's room, so the device keeps its size; a maximized or full screen
    // window stays as it is and the device gives way instead.
    let (inner, monitor, maximized) =
        ctx.input(|i| (i.viewport().inner_rect, i.viewport().monitor_size, i.viewport().maximized.unwrap_or(false)));
    if open {
        app.tools.widened = 0.0;
        if let (Some(inner), false) = (inner, maximized || app.fullscreen) {
            let room = monitor.map_or(f32::INFINITY, |m| m.x - inner.width() - 16.0);
            let grow = panel_width(app).min(room).max(0.0);
            if grow > 0.0 {
                app.tools.widened = grow;
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(inner.width() + grow, inner.height())));
            }
        }
    } else if app.tools.widened > 0.0 {
        if let (Some(inner), false) = (inner, maximized || app.fullscreen) {
            let width = (inner.width() - app.tools.widened).max(880.0);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(width, inner.height())));
        }
        app.tools.widened = 0.0;
    }
}

fn panel_width(app: &App) -> f32 {
    app.model.settings.tools_width.clamp(MIN_WIDTH, MAX_WIDTH)
}

/// Whether the device on screen is jailbroken: its preparation says so, or afc2 answered.
fn jailbroken(app: &App) -> bool {
    app.model.tools.jailbroken == Some(true)
        || app.model.current().is_some_and(|d| lighttouch_model::tools::prepared_jailbroken(&d.record))
}

/// The panel, on the device page while it's open.
pub fn panel(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    if app.model.current().is_none() {
        return;
    }
    if app.model.tools.running() {
        app.model.tools.check_jailbreak();
    }
    // The panel opens on the tab it was last left on, kept in the settings across restarts.
    if !app.tools.tab_restored {
        app.tools.tab_restored = true;
        if let Some(tab) = Tab::ALL.into_iter().find(|t| t.key() == app.model.settings.tools_tab) {
            app.tools.tab = tab;
        }
    }
    let ssh = jailbroken(app);
    // SSH only shows for a jailbroken device; another device shows Import without forgetting the choice.
    let shown_tab = if app.tools.tab == Tab::Ssh && !ssh { Tab::Import } else { app.tools.tab };
    if app.model.settings.tools_tab != app.tools.tab.key() {
        app.model.settings.tools_tab = app.tools.tab.key().into();
        app.model.save_settings();
    }
    let shown = egui::Panel::right("tools")
        .resizable(true)
        .default_size(panel_width(app))
        .size_range(MIN_WIDTH..=MAX_WIDTH)
        .frame(Frame::new().fill(p.container_low).inner_margin(Margin { left: 18, right: 18, top: 14, bottom: 14 }))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(44.0);
                ui.label(widgets::icon_text(icons::TOOLBOX, 20.0).color(p.primary));
                ui.label(RichText::new("Tools").font(theme::title()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::icon_button_sized(ui, &p, icons::CLOSE, "Close Tools", 34.0, true).clicked() {
                        let ctx = ui.ctx().clone();
                        toggle(app, &ctx, None);
                    }
                });
            });
            ui.add_space(6.0);
            let mut tabs = vec![
                (Tab::Import, "Import"),
                (Tab::Files, "Files"),
                (Tab::Apps, "Apps"),
                (Tab::Info, "Info"),
                (Tab::Logs, "Logs"),
            ];
            if ssh {
                tabs.push((Tab::Ssh, "SSH"));
            }
            let mut tab = shown_tab;
            if widgets::segmented(ui, &p, &mut tab, &tabs) {
                app.tools.tab = tab;
            }
            ui.add_space(12.0);
            match shown_tab {
                Tab::Import => import_tab(app, ui),
                Tab::Files => files_tab(app, ui),
                Tab::Apps => apps_tab(app, ui),
                Tab::Info => info_tab(app, ui),
                Tab::Logs => logs_tab(app, ui),
                Tab::Ssh => ssh_tab(app, ui),
            }
        });
    // A dragged width is kept as the drag ends (a window too small to fit the panel doesn't change it).
    let width = shown.response.rect.width().round();
    let released = ui.ctx().input(|i| i.pointer.any_released());
    if released && (width - app.model.settings.tools_width).abs() >= 1.0 && (MIN_WIDTH..=MAX_WIDTH).contains(&width) {
        app.model.settings.tools_width = width;
        app.model.save_settings();
    }
}

/// Files dropped on the window: into the Files tab's folder while it shows, else into the import.
pub fn dropped(app: &mut App, paths: Vec<std::path::PathBuf>) {
    if paths.is_empty() || app.model.current().is_none() {
        return;
    }
    if app.tools.open && app.tools.tab == Tab::Files && app.model.tools.running() {
        app.model.tools.upload(paths);
    } else {
        app.model.import_media(paths);
        // Opened as the Tools button does, so the window widens for it.
        if !app.tools.open {
            app.tools.pending = Some(Tab::Import);
        } else {
            app.tools.tab = Tab::Import;
        }
    }
}

fn stopped_hint(ui: &mut Ui, p: &theme::Palette, text: &str) {
    widgets::card(ui, p, |ui| {
        ui.horizontal(|ui| {
            ui.label(widgets::icon_text(icons::POWER, 18.0).color(p.on_surface_variant));
            ui.label(widgets::muted(p, text));
        });
    });
}

// ---- Import.

fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Song => icons::MUSIC_NOTES,
        Kind::Video => icons::FILM_SLATE,
        Kind::Photo => icons::IMAGE,
    }
}

fn import_tab(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    let refusal = app.model.media_refusal();
    let running = app.model.tools.running();
    let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
    let usable = refusal.is_none() && running;

    // The drop zone: the three places a file can go, and the way to choose files.
    let height = 196.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let lit = hovering && usable;
    let fill = if lit { p.primary_container } else { p.container };
    ui.painter().rect_filled(rect, CornerRadius::same(theme::radius::CARD), fill);
    let outline = if lit { p.primary } else { p.outline };
    dashed_round_rect(ui.painter(), rect.shrink(1.0), theme::radius::CARD as f32, Stroke::new(1.5, outline));
    let alpha = if usable { 1.0 } else { 0.45 };
    let lanes = [(Kind::Song, "Music"), (Kind::Video, "Videos"), (Kind::Photo, "Photos")];
    let lane_w = 84.0;
    let start = rect.center().x - lane_w * 1.5;
    for (i, (kind, label)) in lanes.iter().enumerate() {
        let c = egui::pos2(start + lane_w * (i as f32 + 0.5), rect.top() + 44.0);
        let tint = if lit { p.on_primary_container } else { p.primary };
        ui.painter().circle_filled(c, 21.0, tint.gamma_multiply(if lit { 0.18 } else { 0.14 } * alpha));
        ui.painter().text(
            c,
            Align2::CENTER_CENTER,
            kind_icon(*kind),
            FontId::new(21.0, theme::icons()),
            tint.gamma_multiply(alpha),
        );
        ui.painter().text(
            c + vec2(0.0, 33.0),
            Align2::CENTER_CENTER,
            *label,
            FontId::new(12.0, theme::medium()),
            p.on_surface_variant.gamma_multiply(alpha),
        );
    }
    let headline = if lit { "Drop to import" } else { "Drop music, videos and photos here" };
    ui.painter().text(
        egui::pos2(rect.center().x, rect.top() + 112.0),
        Align2::CENTER_CENTER,
        headline,
        FontId::new(14.5, theme::semibold()),
        p.on_surface.gamma_multiply(alpha),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                egui::pos2(rect.left() + 16.0, rect.top() + 132.0),
                rect.max - vec2(16.0, 12.0),
            ))
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    match (&refusal, running) {
        (Some(why), _) => {
            child.label(RichText::new(why).size(12.5).color(theme::warning(&p)));
        }
        (None, false) => {
            child.label(widgets::muted(&p, "Start the device to import.").size(12.5));
        }
        (None, true) => {
            let row_w = 290.0;
            child.allocate_ui_with_layout(vec2(row_w, 44.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if widgets::primary(ui, &p, "Choose files…").clicked() {
                    if let Some(files) =
                        rfd::FileDialog::new().set_title("Import music, videos and photos").pick_files()
                    {
                        app.model.import_media(files);
                    }
                }
                if widgets::text_button(ui, &p, "Choose a folder…").clicked() {
                    if let Some(folders) = rfd::FileDialog::new().set_title("Import a folder").pick_folders() {
                        app.model.import_media(folders);
                    }
                }
            });
        }
    }

    let snapshot = app.model.media_snapshot();
    if snapshot.items.is_empty() && snapshot.skipped == 0 {
        ui.add_space(14.0);
        ui.label(
            widgets::muted(
                &p,
                "Songs go to Music, movies to Videos and pictures to Photos. Files iOS can't play are converted first; \
                 importing the same file again doesn't add it twice.",
            )
            .size(12.5),
        );
        return;
    }
    ui.add_space(8.0);
    let (finished, total) = snapshot.count();
    ui.horizontal(|ui| {
        ui.set_min_height(32.0);
        let summary = if snapshot.active() {
            format!("Importing · {finished} of {total} done")
        } else {
            format!("{total} item{}", if total == 1 { "" } else { "s" })
        };
        ui.label(RichText::new(summary).font(theme::label()).color(p.primary));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if snapshot.items.iter().any(|i| !i.active()) && widgets::text_button(ui, &p, "Clear finished").clicked() {
                if let Some(d) = app.model.current() {
                    let id = d.id.clone();
                    app.model.imports.clear_finished(&id);
                }
            }
        });
    });
    if snapshot.skipped > 0 {
        let n = snapshot.skipped;
        ui.label(
            widgets::muted(
                &p,
                format!("{n} file{} skipped: not music, videos or photos.", if n == 1 { "" } else { "s" }),
            )
            .size(12.5),
        );
        ui.add_space(4.0);
    }
    let record = app.model.current().map(|d| d.id.clone()).unwrap_or_default();
    egui::ScrollArea::vertical().id_salt("import-queue").auto_shrink([false, false]).show(ui, |ui| {
        for item in &snapshot.items {
            queue_row(app, ui, &record, item);
            ui.add_space(4.0);
        }
    });
}

fn queue_row(app: &mut App, ui: &mut Ui, record: &str, item: &media::Item) {
    let p = app.palette;
    Frame::new()
        .fill(p.container)
        .corner_radius(CornerRadius::same(theme::radius::ROW))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (tile, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                let (fill, fg) = match item.state {
                    State::Failed => (p.error_container, p.on_error_container),
                    State::Done => (p.container_highest, p.on_surface_variant),
                    _ => (p.primary_container, p.on_primary_container),
                };
                ui.painter().rect_filled(tile, CornerRadius::same(10), fill);
                ui.painter().text(
                    tile.center(),
                    Align2::CENTER_CENTER,
                    kind_icon(item.kind),
                    FontId::new(18.0, theme::icons()),
                    fg,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let w = (ui.available_width() - 76.0).max(80.0);
                    ui.set_max_width(w);
                    ui.add(egui::Label::new(RichText::new(&item.name).size(14.0)).truncate())
                        .on_hover_text(item.path.display().to_string());
                    let (text, color) = match item.state {
                        State::Failed => (item.status.clone(), p.error),
                        State::Done => (item.status.clone(), p.on_surface_variant),
                        State::Converting | State::Checking => (
                            match item.progress {
                                Some(f) if f > 0.0 => format!("{} · {:.0}%", item.status, f * 100.0),
                                _ => item.status.clone(),
                            },
                            p.on_surface_variant,
                        ),
                        _ => (item.status.clone(), p.on_surface_variant),
                    };
                    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(color)).wrap());
                    if item.active() && item.state != State::Waiting {
                        widgets::progress(ui, &p, item.progress, w);
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if item.cancellable() {
                        if widgets::icon_button_sized(ui, &p, icons::CLOSE, "Cancel", 30.0, true).clicked() {
                            app.model.imports.cancel(record, item.id);
                        }
                    } else if item.state == State::Failed && !item.final_failure {
                        if widgets::text_button(ui, &p, "Retry").clicked() {
                            app.model.imports.retry(record, item.id);
                        }
                    } else if item.state == State::Done {
                        ui.label(widgets::icon_text(icons::CHECK, 18.0).color(p.primary));
                    }
                });
            });
        });
}

/// A rounded rectangle's outline in dashes (egui strokes only solid round rects).
fn dashed_round_rect(painter: &egui::Painter, rect: Rect, radius: f32, stroke: Stroke) {
    let mut points = Vec::new();
    let corners = [
        (rect.right_top() + vec2(-radius, radius), -90.0f32),
        (rect.right_bottom() + vec2(-radius, -radius), 0.0),
        (rect.left_bottom() + vec2(radius, -radius), 90.0),
        (rect.left_top() + vec2(radius, radius), 180.0),
    ];
    for (center, start) in corners {
        for step in 0..=8 {
            let a = (start + step as f32 * 90.0 / 8.0).to_radians();
            points.push(center + vec2(a.cos(), a.sin()) * radius);
        }
    }
    points.push(points[0]);
    painter.extend(egui::Shape::dashed_line(&points, stroke, 7.0, 5.0));
}

// ---- Files.

fn files_tab(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    if !app.model.tools.running() {
        stopped_hint(ui, &p, "Start the device to browse its files.");
        return;
    }
    if app.model.tools.files.location.is_none() {
        app.model.tools.open_location(Location::Media);
    }
    let location = app.model.tools.files.location.clone().unwrap_or(Location::Media);
    let busy = app.model.tools.files.transfer.is_some();
    ui.horizontal(|ui| {
        let chip = widgets::chip_menu(ui, &p, &location.label());
        egui::Popup::menu(&chip).show(|ui| {
            ui.set_min_width(220.0);
            if ui.button(widgets::icon_label(icons::FOLDER, "Media", None)).clicked() {
                app.model.tools.open_location(Location::Media);
                app.tools.selected.clear();
            }
            if jailbroken(app)
                && ui.button(widgets::icon_label(icons::HARD_DRIVES, "Whole file system", None)).clicked()
            {
                app.model.tools.open_location(Location::Root);
                app.tools.selected.clear();
            }
            let apps = app.model.store.installed_apps.list.clone().unwrap_or_default();
            if !apps.is_empty() {
                ui.separator();
                ui.label(widgets::muted(&p, "App documents").size(12.0));
                for a in apps {
                    let name = lighttouch_model::store::app_title(&a).to_string();
                    if ui.button(widgets::icon_label(icons::SQUARES_FOUR, &name, None)).clicked() {
                        app.model.tools.open_location(Location::App { bundle_id: a.bundle_id.clone(), name });
                        app.tools.selected.clear();
                    }
                }
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button_sized(ui, &p, icons::UPLOAD, "Copy files here from this computer", 34.0, !busy)
                .clicked()
            {
                if let Some(files) = rfd::FileDialog::new().set_title("Copy to the device").pick_files() {
                    app.model.tools.upload(files);
                }
            }
            if widgets::icon_button_sized(ui, &p, icons::FOLDER_PLUS, "New folder", 34.0, !busy).clicked() {
                app.tools.new_folder = Some("New folder".into());
            }
            if widgets::icon_button_sized(ui, &p, icons::ARROW_CLOCKWISE, "Refresh", 34.0, !busy).clicked() {
                app.model.tools.list_again();
            }
            let can_up = app.model.tools.can_go_up();
            if widgets::icon_button_sized(ui, &p, icons::ARROW_UP, "Up a folder", 34.0, can_up && !busy).clicked() {
                app.model.tools.up();
                app.tools.selected.clear();
            }
        });
    });
    let path = app.model.tools.files.path.clone();
    ui.add(egui::Label::new(widgets::muted(&p, &path).size(12.5)).truncate()).on_hover_text(&path);
    ui.add_space(4.0);

    if let Some(t) = app.model.tools.files.transfer.clone() {
        ui.horizontal(|ui| {
            let detail = if t.total > 0 {
                format!("{} · {} of {}", t.label, format_bytes(t.done), format_bytes(t.total))
            } else {
                t.label.clone()
            };
            ui.label(RichText::new(detail).size(12.5));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::text_button(ui, &p, "Cancel").clicked() {
                    app.model.tools.cancel_transfer();
                }
            });
        });
        let f = (t.total > 0).then(|| t.done as f32 / t.total as f32);
        widgets::progress(ui, &p, f, ui.available_width());
        ui.add_space(6.0);
    }
    if let Some(e) = app.model.tools.files.error.clone() {
        ui.label(RichText::new(e).size(12.5).color(p.error));
    } else if let Some(n) = app.model.tools.files.notice.clone() {
        ui.label(widgets::muted(&p, n).size(12.5));
    }

    if let Some(name) = app.tools.new_folder.as_mut() {
        let mut done = None;
        ui.horizontal(|ui| {
            let edit = ui.add(egui::TextEdit::singleline(name).desired_width(ui.available_width() - 150.0));
            edit.request_focus();
            if widgets::tonal(ui, &p, "Make").clicked()
                || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            {
                done = Some(true);
            }
            if widgets::text_button(ui, &p, "Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                done = Some(false);
            }
        });
        match done {
            Some(true) => {
                let name = app.tools.new_folder.take().unwrap_or_default();
                app.model.tools.make_folder(&name);
            }
            Some(false) => app.tools.new_folder = None,
            None => {}
        }
    }

    let loading = app.model.tools.files.loading;
    let entries = app.model.tools.files.entries.clone();
    egui::ScrollArea::vertical().id_salt(("files", &path)).auto_shrink([false, false]).show(ui, |ui| {
        let Some(entries) = entries else {
            if loading {
                ui.add_space(20.0);
                ui.vertical_centered(|ui| widgets::spinner(ui, &p, 22.0));
            }
            return;
        };
        if entries.is_empty() {
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                ui.label(widgets::muted(&p, "This folder is empty. Drop files here to copy them in.").size(12.5))
            });
        }
        for entry in entries {
            file_row(app, ui, &path, &entry, busy);
        }
    });
}

/// One entry: a click selects it (Ctrl or Shift adds to the selection), a double click opens a folder, and the row
/// under the pointer or selected shows its actions at its end (on the whole selection when it's part of one). Nothing
/// above the list moves as the selection changes.
fn file_row(app: &mut App, ui: &mut Ui, path: &str, entry: &lighttouch_services::files::Entry, busy: bool) {
    let p = app.palette;
    let selected = app.tools.selected.contains(&entry.name);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let hovered = ui.rect_contains_pointer(rect);
    let renaming = app.tools.renaming.as_ref().is_some_and(|(old, _)| *old == entry.name);
    let confirming = app.tools.confirm_delete.as_ref().is_some_and(|(row, _)| *row == entry.name);
    // The names the row's actions apply to.
    let targets: Vec<String> = if selected && app.tools.selected.len() > 1 {
        app.tools.selected.iter().cloned().collect()
    } else {
        vec![entry.name.clone()]
    };
    let actions = confirming || ((hovered || selected) && !busy && !renaming);
    let fill = if selected {
        p.primary_container
    } else if hovered {
        p.container_high
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
    let icon = if entry.directory { icons::FOLDER } else { file_icon(&entry.name) };
    let fg = if selected { p.on_primary_container } else { p.on_surface };
    ui.painter().text(
        rect.left_center() + vec2(18.0, 0.0),
        Align2::CENTER_CENTER,
        icon,
        FontId::new(18.0, theme::icons()),
        if entry.directory { p.primary } else { p.on_surface_variant },
    );
    let actions_w = if confirming { 236.0 } else { 112.0 };
    let name_rect = Rect::from_min_max(
        egui::pos2(rect.left() + 38.0, rect.top()),
        egui::pos2(rect.right() - if actions { actions_w } else { 80.0 }, rect.bottom()),
    );
    if renaming {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                // The whole row's height, so the field and its buttons center on the row as its name did.
                .max_rect(name_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let mut done = None;
        if let Some((_, new)) = app.tools.renaming.as_mut() {
            // A field no taller than the row's name line allows (the theme's default is taller than a 40 pt row).
            let edit = child.add(
                egui::TextEdit::singleline(new)
                    .font(FontId::new(13.5, egui::FontFamily::Proportional))
                    .margin(Margin::symmetric(8, 4))
                    .min_size(vec2(0.0, 28.0))
                    .align(Align2::LEFT_CENTER)
                    .desired_width(name_rect.width() - 76.0),
            );
            if std::mem::take(&mut app.tools.focus_rename) {
                edit.request_focus();
            }
            let enter = edit.lost_focus() && child.input(|i| i.key_pressed(egui::Key::Enter));
            if widgets::icon_button_sized(&mut child, &p, icons::CHECK, "Rename", 30.0, true).clicked() || enter {
                done = Some(true);
            }
            if widgets::icon_button_sized(&mut child, &p, icons::CLOSE, "Cancel", 30.0, true).clicked()
                || child.input(|i| i.key_pressed(egui::Key::Escape))
            {
                done = Some(false);
            }
        }
        match done {
            Some(true) => {
                if let Some((old, new)) = app.tools.renaming.take() {
                    if old != new {
                        app.model.tools.rename(&old, &new);
                        app.tools.selected.clear();
                    }
                }
            }
            Some(false) => app.tools.renaming = None,
            None => {}
        }
    } else {
        let mut job = egui::text::LayoutJob::simple_singleline(
            entry.name.clone(),
            FontId::new(13.5, egui::FontFamily::Proportional),
            fg,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(name_rect.width());
        let galley = ui.painter().layout_job(job);
        ui.painter().galley(egui::pos2(name_rect.left(), rect.center().y - galley.size().y / 2.0), galley, fg);
    }
    if actions {
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    egui::pos2(rect.right() - actions_w, rect.top()),
                    rect.max - vec2(6.0, 0.0),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        if confirming {
            // The question, Keep and Delete at the row's end, each sized to its words at the row's inline height.
            let names = app.tools.confirm_delete.as_ref().map(|(_, n)| n.clone()).unwrap_or_default();
            if widgets::danger_compact(&mut child, "Delete").clicked() {
                app.model.tools.delete(&names);
                app.tools.selected.clear();
                app.tools.confirm_delete = None;
            }
            let keep = child.add(
                egui::Button::new(RichText::new("Keep").size(13.0).color(p.primary).family(theme::medium()))
                    .frame(false)
                    .min_size(vec2(0.0, 28.0)),
            );
            if keep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                app.tools.confirm_delete = None;
            }
            let question = match names.len() {
                1 if entry.directory => "Delete this folder?".to_string(),
                1 => "Delete this file?".to_string(),
                n => format!("Delete {n} items?"),
            };
            child.label(widgets::muted(&p, question).size(12.5));
        } else {
            let several = targets.len() > 1;
            let delete_tip = if several { format!("Delete {} items…", targets.len()) } else { "Delete…".into() };
            if widgets::icon_button_sized(&mut child, &p, icons::TRASH, &delete_tip, 32.0, true).clicked() {
                app.tools.confirm_delete = Some((entry.name.clone(), targets.clone()));
            }
            if !several && widgets::icon_button_sized(&mut child, &p, icons::PENCIL, "Rename", 32.0, true).clicked() {
                app.tools.confirm_delete = None;
                app.tools.renaming = Some((entry.name.clone(), entry.name.clone()));
                app.tools.focus_rename = true;
            }
            let save_tip = if several {
                format!("Save {} items to this computer…", targets.len())
            } else {
                "Save to this computer…".into()
            };
            if widgets::icon_button_sized(&mut child, &p, icons::DOWNLOAD, &save_tip, 32.0, true).clicked() {
                if let Some(folder) = rfd::FileDialog::new().set_title("Save to").pick_folder() {
                    app.model.tools.download(&targets, folder);
                }
            }
        }
    } else if !renaming && !entry.directory {
        ui.painter().text(
            rect.right_center() - vec2(10.0, 0.0),
            Align2::RIGHT_CENTER,
            format_bytes(entry.size),
            FontId::new(12.0, egui::FontFamily::Proportional),
            p.on_surface_variant,
        );
    }
    if renaming {
        return;
    }
    if r.double_clicked() && entry.directory {
        let next = lighttouch_services::files::join(path, &entry.name);
        app.model.tools.open(&next);
        app.tools.selected.clear();
        app.tools.confirm_delete = None;
    } else if r.clicked() {
        app.tools.confirm_delete = None;
        let multi = ui.input(|i| i.modifiers.command || i.modifiers.shift);
        if !multi {
            // A second click on the only selected row keeps it selected, so a slow double click still opens it.
            app.tools.selected.clear();
            app.tools.selected.insert(entry.name.clone());
        } else if selected {
            app.tools.selected.remove(&entry.name);
        } else {
            app.tools.selected.insert(entry.name.clone());
        }
    }
}

fn file_icon(name: &str) -> &'static str {
    match Kind::from_ext(name) {
        Some(Kind::Song) => icons::FILE_AUDIO,
        Some(Kind::Video) => icons::FILE_VIDEO,
        Some(Kind::Photo) => icons::FILE_IMAGE,
        None => icons::FILE,
    }
}

trait FromExt {
    fn from_ext(name: &str) -> Option<Kind>;
}

impl FromExt for Kind {
    fn from_ext(name: &str) -> Option<Kind> {
        lighttouch_services::media::kind_from_name(std::path::Path::new(name))
    }
}

// ---- Apps.

fn apps_tab(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    let running = app.model.tools.running();
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button_sized(ui, &p, icons::ARROW_CLOCKWISE, "Refresh", 32.0, running).clicked() {
                app.model.tools.load_apps(true);
            }
            super::store::queue_button(app, ui);
        });
    });
    ui.add_space(8.0);
    if !running {
        stopped_hint(ui, &p, "Start the device to see its apps.");
        return;
    }
    // The list follows installs and removals, which the Legacy Store's own list (user apps) sees.
    app.model.store.refresh_installed(false);
    let user: Option<Vec<String>> =
        app.model.store.installed_apps.list.as_ref().map(|l| l.iter().map(|a| a.bundle_id.clone()).collect());
    if user.is_some() && user != app.tools.apps_seen {
        let first = app.tools.apps_seen.is_none();
        app.tools.apps_seen = user;
        app.model.tools.load_apps(!first);
    }
    app.model.tools.load_apps(false);
    let list = match app.model.tools.apps.clone() {
        Some(Ok(list)) => list,
        Some(Err(e)) => {
            ui.label(RichText::new(e).size(12.5).color(p.error));
            if widgets::text_button(ui, &p, "Try again").clicked() {
                app.model.tools.load_apps(true);
            }
            return;
        }
        None => {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| widgets::spinner(ui, &p, 22.0));
            return;
        }
    };
    let removing = app.model.store.removing.clone();
    if let Some(problem) = app.model.session.as_ref().and_then(|s| s.open_problem.clone()) {
        ui.label(RichText::new(problem).size(12.5).color(p.error));
        ui.add_space(4.0);
    }
    egui::ScrollArea::vertical().id_salt("tools-apps").auto_shrink([false, false]).show(ui, |ui| {
        let mut system_header = false;
        if list.first().is_some_and(|a| !a.system) {
            ui.label(widgets::muted(&p, "Installed").size(12.0));
        }
        for a in list {
            if a.system && !system_header {
                system_header = true;
                ui.add_space(6.0);
                ui.label(widgets::muted(&p, "Part of iOS").size(12.0));
            }
            app_row(app, ui, &a, removing.as_deref());
        }
    });
}

fn app_row(app: &mut App, ui: &mut Ui, a: &lighttouch_services::instproxy::GuestApp, removing: Option<&str>) {
    let p = app.palette;
    ui.horizontal(|ui| {
        ui.set_min_height(50.0);
        // Icons come from SpringBoard one at a time; rows out of sight don't ask yet.
        let (tile, _) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::hover());
        let png = if ui.is_rect_visible(tile) { app.model.tools.icon(&a.bundle_id).cloned() } else { None };
        match png {
            Some(bytes) => {
                egui::Image::from_bytes(format!("bytes://guest-icon/{}.png", a.bundle_id), bytes)
                    .corner_radius(CornerRadius::same(9))
                    .paint_at(ui, tile);
            }
            None => {
                ui.painter().rect_filled(tile, CornerRadius::same(9), p.container_highest);
                let letter = a.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
                ui.painter().text(
                    tile.center(),
                    Align2::CENTER_CENTER,
                    letter,
                    FontId::new(16.0, theme::semibold()),
                    p.on_surface_variant,
                );
            }
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.set_max_width(ui.available_width() - if a.system { 70.0 } else { 110.0 });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add(egui::Label::new(RichText::new(&a.name).size(14.0)).truncate());
                if let Some(v) = a.version.as_deref().filter(|v| !v.is_empty()) {
                    ui.label(widgets::muted(&p, v).size(12.0));
                }
                if a.system {
                    ui.label(widgets::muted(&p, "system").size(12.0));
                }
            });
            ui.add(
                egui::Label::new(widgets::muted(&p, &a.bundle_id).size(12.0).monospace()).truncate().selectable(true),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Documents (house_arrest) and removal are for apps the user installed; iOS's own keep Open in line.
            if a.system {
                ui.add_space(32.0 + ui.spacing().item_spacing.x);
            } else {
                let more = widgets::icon_button_sized(ui, &p, icons::MORE, "More", 32.0, true);
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(200.0);
                    if ui.button(widgets::icon_label(icons::FOLDER, "Show its documents", None)).clicked() {
                        app.model
                            .tools
                            .open_location(Location::App { bundle_id: a.bundle_id.clone(), name: a.name.clone() });
                        app.tools.tab = Tab::Files;
                    }
                    if ui
                        .add_enabled(
                            removing.is_none(),
                            egui::Button::new(widgets::icon_label(icons::TRASH, "Remove…", None)),
                        )
                        .clicked()
                    {
                        app.dialog = Some(Dialog::RemoveApp { bundle_id: a.bundle_id.clone(), name: a.name.clone() });
                    }
                });
            }
            let opening = app.model.session.as_ref().and_then(|s| s.opening.clone());
            if removing == Some(a.bundle_id.as_str()) || opening.as_deref() == Some(a.bundle_id.as_str()) {
                widgets::spinner(ui, &p, 16.0);
            } else if ui.add_enabled_ui(opening.is_none(), |ui| widgets::text_button(ui, &p, "Open")).inner.clicked() {
                // One Open at a time: the others wait (greyed) until iOS answers this one.
                app.model.open_app(&a.bundle_id);
            }
        });
    });
}

// ---- Info.

fn info_tab(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    let Some(device) = app.model.current().cloned() else { return };
    if app.tools.record.as_ref().is_none_or(|r| r.id != device.id) {
        let (tx, rx) = mpsc::channel();
        let record = device.record.clone();
        std::thread::spawn(move || {
            let _ = tx.send(details::space(&record));
        });
        app.tools.record = Some(RecordFacts {
            id: device.id.clone(),
            facts: details::facts(&device.record),
            space: None,
            measuring: Some(rx),
        });
    }
    if let Some(r) = app.tools.record.as_mut() {
        if let Some(space) = r.measuring.as_ref().and_then(|rx| rx.try_recv().ok()) {
            r.space = Some(space);
            r.measuring = None;
        } else if r.measuring.is_some() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
    let running = app.model.tools.running();
    if running {
        app.model.tools.load_facts(false, &device.board);
    }
    let mut refresh = false;
    // The kernel log is one tab away (Logs), so Info keeps only its own refresh, as the other tabs do.
    ui.horizontal(|ui| {
        if widgets::text_button(ui, &p, "Device folder").clicked() {
            if let Some(folder) = device.record.state_path.parent() {
                super::settings::open_path(folder);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button_sized(ui, &p, icons::ARROW_CLOCKWISE, "Ask iOS again", 32.0, running).clicked() {
                refresh = true;
            }
        });
    });
    ui.add_space(6.0);
    let record = app.tools.record.as_ref().unwrap();
    let f = &record.facts;
    let space = record.space.clone();
    let live = app.model.tools.facts.clone();
    egui::ScrollArea::vertical().id_salt("tools-info").auto_shrink([false, false]).show(ui, |ui| {
        if running {
            // The developer's table: everything iOS reports, by key, as the iOS-Emulator fork shows it.
            widgets::section(ui, &p, "Reported by iOS");
            widgets::card(ui, &p, |ui| match &live {
                None => {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, &p, 16.0);
                        ui.label(widgets::muted(&p, "Asking the device…"));
                    });
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e).size(13.0).color(p.error));
                    if widgets::text_button(ui, &p, "Try again").clicked() {
                        refresh = true;
                    }
                }
                Some(Ok(rows)) => {
                    let key_w = (ui.available_width() * 0.42).clamp(130.0, 230.0);
                    for (i, (key, value)) in rows.iter().enumerate() {
                        value_row(ui, &p, key, value, key_w, i % 2 == 1);
                    }
                }
            });
        } else {
            section(ui, &p, "Device", Some("Start the device for everything iOS reports about itself."), |ui| {
                let model = match &f.model_number {
                    Some(number) => format!("{} ({number})", device.model),
                    None => device.model.clone(),
                };
                fact(ui, &p, "Model", &model);
                fact(ui, &p, "iOS", &f.ios);
                fact(ui, &p, "Board", &device.board);
                for (label, value) in
                    [("Serial number", &f.serial_number), ("UDID", &f.udid), ("Wi-Fi address", &f.wifi_mac)]
                {
                    if let Some(value) = value {
                        fact(ui, &p, label, value);
                    }
                }
            });
        }
        if let Some(s) = details::board_specs(&device.board) {
            let note = "As on the real device; LightTouch emulates it, so speed depends on your computer.";
            section(ui, &p, "Hardware", Some(note), |ui| {
                fact(ui, &p, "Chip", s.chip);
                fact(ui, &p, "CPU", s.cpu);
                fact(ui, &p, "GPU", s.gpu);
                fact(ui, &p, "Memory", s.memory);
                fact(ui, &p, "Screen", s.screen);
                fact(
                    ui,
                    &p,
                    "Motion sensors",
                    if s.gyroscope { "Accelerometer and gyroscope" } else { "Accelerometer" },
                );
            });
        }
        let note = details::storage_note(&device.board, &device.build, "this computer");
        section(ui, &p, "Storage", Some(&note), |ui| {
            if let Some(bytes) = f.flash_bytes {
                fact(ui, &p, "Disk size", &format!("{} of flash", format_bytes(bytes)));
            }
            match &space {
                None => fact(ui, &p, "On this computer", "Measuring…"),
                Some(u) => {
                    fact(ui, &p, "On this computer", &format_bytes(u.total()));
                    fact(ui, &p, "Prepared system", &format_bytes(u.base));
                    fact(ui, &p, "Changes since then", &format_bytes(u.changes));
                    if u.logs > 0 {
                        fact(ui, &p, "Engine logs", &format_bytes(u.logs));
                    }
                }
            }
        });
        section(ui, &p, "LightTouch", None, |ui| {
            if let Some(serial) = f.tools_serial {
                let verdict = f.tools_verdict.as_deref().filter(|v| *v != "good");
                let tools = verdict.map_or(format!("Serial {serial}"), |v| format!("Serial {serial} ({v})"));
                fact(ui, &p, "Guest tools", &tools);
            }
            if let Some(created) = &f.created {
                fact(ui, &p, "Prepared", &created.chars().take(16).collect::<String>().replacen('T', " ", 1));
            }
            fact(ui, &p, "Record", &device.id);
            if device.dirty {
                fact(ui, &p, "State", "Not shut down cleanly; it recovers at the next start");
            }
        });
        ui.add_space(12.0);
    });
    if refresh {
        app.model.tools.load_facts(true, &device.board);
    }
}

/// One row of the developer's table: the key in a column (truncated, whole on hover), the value selectable for
/// copying and wrapped; every other row shaded.
fn value_row(ui: &mut Ui, p: &theme::Palette, key: &str, value: &str, key_w: f32, shaded: bool) {
    // A slot painted under the row once its height is known.
    let background = ui.painter().add(egui::Shape::Noop);
    let response = ui.horizontal_top(|ui| {
        ui.set_min_height(22.0);
        ui.allocate_ui_with_layout(vec2(key_w, 18.0), egui::Layout::left_to_right(egui::Align::Min), |ui| {
            ui.set_min_width(key_w);
            ui.set_max_width(key_w);
            ui.add(egui::Label::new(widgets::muted(p, key).size(12.5)).truncate()).on_hover_text(key);
        });
        // A long value (keys, certificates) shows its start until clicked open, so one key doesn't fill the tab.
        let long = value.chars().count() > 120;
        let id = egui::Id::unique(("tools-info-open", key));
        let open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
        ui.vertical(|ui| {
            let shown = if long && !open {
                format!("{}…", value.chars().take(100).collect::<String>())
            } else {
                value.to_string()
            };
            ui.add(egui::Label::new(RichText::new(shown).size(12.5)).selectable(true).wrap());
            if long && widgets::text_button(ui, p, if open { "Show less" } else { "Show all" }).clicked() {
                ui.data_mut(|d| d.insert_temp(id, !open));
            }
        });
    });
    if shaded {
        let rect =
            Rect::from_x_y_ranges(ui.max_rect().x_range(), response.response.rect.y_range()).expand2(vec2(6.0, 1.0));
        ui.painter().set(background, egui::Shape::rect_filled(rect, CornerRadius::same(4), p.container_high));
    }
}

fn section(ui: &mut Ui, p: &theme::Palette, title: &str, note: Option<&str>, add: impl FnOnce(&mut Ui)) {
    widgets::section(ui, p, title);
    widgets::card(ui, p, add);
    if let Some(note) = note {
        ui.add_space(4.0);
        ui.label(widgets::muted(p, note).size(12.0));
    }
}

/// One fact: its label in a fixed column, its value selectable for copying.
fn fact(ui: &mut Ui, p: &theme::Palette, label: &str, value: &str) {
    ui.horizontal_top(|ui| {
        ui.set_min_height(24.0);
        let column = egui::Layout::left_to_right(egui::Align::Min);
        ui.allocate_ui_with_layout(vec2(118.0, 18.0), column, |ui| {
            ui.set_min_width(118.0);
            ui.label(widgets::muted(p, label).size(13.0));
        });
        ui.add(egui::Label::new(RichText::new(value).size(13.0)).selectable(true).wrap());
    });
}

// ---- Logs.

fn logs_tab(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    let mut view = app.tools.log_view;
    let running = app.model.tools.running();
    let serial = app.model.current().map(|d| d.record.state_path.join("serial.log"));
    if view == LogView::Device && running && !app.model.tools.logs.following && app.model.tools.logs.error.is_none() {
        app.model.tools.follow_log();
    }
    if view == LogView::Kernel {
        if let Some(serial) = &serial {
            app.model.tools.refresh_kernel(serial);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
    }
    // One row: the two logs (or, while searching, the search field in their place), then search, clear and save.
    ui.horizontal(|ui| {
        ui.set_min_height(40.0);
        if app.tools.log_search {
            // Clear (device log) and save stay beside it.
            let icons_w = if view == LogView::Device { 2.0 * 38.0 } else { 38.0 };
            let w = (ui.available_width() - icons_w - 40.0).max(120.0);
            let edit = ui.add(
                egui::TextEdit::singleline(&mut app.tools.log_filter)
                    .hint_text(if view == LogView::Device { "Search the device log" } else { "Search the kernel log" })
                    .desired_width(w),
            );
            if std::mem::take(&mut app.tools.focus_search) {
                edit.request_focus();
            }
            let escape = edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape));
            if widgets::icon_button_sized(ui, &p, icons::CLOSE, "Close the search", 30.0, true).clicked() || escape {
                app.tools.log_search = false;
                app.tools.log_filter.clear();
            }
        } else if widgets::segmented(ui, &p, &mut view, &[(LogView::Device, "Device"), (LogView::Kernel, "Kernel")]) {
            app.tools.log_view = view;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button_sized(ui, &p, icons::DOWNLOAD, "Save the log as a text file…", 32.0, true).clicked()
            {
                let text = log_text(app, view, "");
                let name = if view == LogView::Device { "device-log.txt" } else { "kernel-log.txt" };
                if let Some(path) = rfd::FileDialog::new().set_title("Save the log").set_file_name(name).save_file() {
                    match std::fs::write(&path, text) {
                        Ok(()) => app.model.notify(format!("Log saved to {}", path.display())),
                        Err(e) => app.model.error = Some(format!("Couldn't save the log: {e}")),
                    }
                }
            }
            if view == LogView::Device
                && widgets::icon_button_sized(ui, &p, icons::TRASH, "Clear", 32.0, true).clicked()
            {
                app.model.tools.clear_log();
            }
            if !app.tools.log_search
                && widgets::icon_button_sized(ui, &p, icons::SEARCH, "Search the log", 32.0, true).clicked()
            {
                app.tools.log_search = true;
                app.tools.focus_search = true;
            }
        });
    });
    ui.add_space(6.0);
    if view == LogView::Device {
        if let Some(e) = app.model.tools.logs.error.clone() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(e).size(12.5).color(p.error));
                if running && widgets::text_button(ui, &p, "Try again").clicked() {
                    app.model.tools.logs.error = None;
                }
            });
        } else if !running && app.model.tools.logs.lines.is_empty() {
            stopped_hint(ui, &p, "Start the device to follow its log.");
            return;
        }
    }
    let filter = app.tools.log_filter.clone();
    let text = log_text(app, view, &filter);
    Frame::new()
        .fill(p.container_lowest)
        .corner_radius(CornerRadius::same(theme::radius::ROW))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::both()
                .id_salt(("tools-log", view == LogView::Device))
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if text.is_empty() {
                        let empty = match view {
                            LogView::Device => "Waiting for the device to log something…",
                            LogView::Kernel => "No kernel log yet. It's written while the device runs.",
                        };
                        ui.label(widgets::muted(&p, empty).size(12.5));
                    } else {
                        ui.add(egui::Label::new(RichText::new(text).monospace().size(11.5)).selectable(true).extend());
                    }
                });
        });
}

fn log_text(app: &App, view: LogView, filter: &str) -> String {
    let filter = filter.trim().to_lowercase();
    let keep = |line: &str| filter.is_empty() || line.to_lowercase().contains(&filter);
    match view {
        LogView::Device => {
            let lines: Vec<&str> = app.model.tools.logs.lines.iter().map(String::as_str).filter(|l| keep(l)).collect();
            lines.join("\n")
        }
        LogView::Kernel => {
            let lines: Vec<&str> = app.model.tools.logs.kernel.lines().filter(|l| keep(l)).collect();
            lines.join("\n")
        }
    }
}

// ---- SSH.

fn ssh_tab(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    if !app.model.tools.running() {
        stopped_hint(ui, &p, "Start the device to reach it over SSH.");
        return;
    }
    let forward = app.model.tools.forward.clone();
    let mut on = matches!(forward, Forward::Listening { .. });
    widgets::card(ui, &p, |ui| {
        let changed = widgets::setting_row(
            ui,
            &p,
            icons::PLUGS_CONNECTED,
            "Forward SSH",
            "A port on this computer to the device's port 22, over the USB cable",
            |ui| widgets::switch(ui, &p, &mut on).changed(),
        );
        if changed {
            if on {
                match app.tools.ssh_port.trim().parse::<u16>() {
                    Ok(port) if port >= 1024 => app.model.tools.start_forward(port),
                    _ => app.model.error = Some("Pick a port from 1024 to 65535.".into()),
                }
            } else {
                app.model.tools.stop_forward();
            }
        }
        ui.horizontal(|ui| {
            ui.set_min_height(36.0);
            ui.add_space(30.0);
            ui.label(widgets::muted(&p, "Port").size(13.0));
            ui.add_enabled(!on, egui::TextEdit::singleline(&mut app.tools.ssh_port).desired_width(70.0));
        });
    });
    ui.add_space(10.0);
    match &forward {
        Forward::Listening { port, connections } => {
            let status = match connections {
                0 => format!("Listening on 127.0.0.1:{port}"),
                1 => format!("Listening on 127.0.0.1:{port} · 1 connection"),
                n => format!("Listening on 127.0.0.1:{port} · {n} connections"),
            };
            ui.label(RichText::new(status).size(13.0).color(p.primary));
            ui.add_space(6.0);
            let command = format!("ssh root@127.0.0.1 -p {port}");
            Frame::new()
                .fill(p.container_lowest)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(&command).monospace().size(13.0)).selectable(true));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::icon_button_sized(ui, &p, icons::COPY, "Copy", 30.0, true).clicked() {
                                ui.ctx().copy_text(command.clone());
                                app.model.notify("Copied");
                            }
                        });
                    });
                });
            ui.add_space(4.0);
            ui.label(
                widgets::muted(
                    &p,
                    "Log in with the device's password (alpine unless you've changed it). Key logins aren't passed on.",
                )
                .size(12.5),
            );
        }
        Forward::Failed(e) => {
            ui.label(RichText::new(e).size(12.5).color(p.error));
        }
        Forward::Off => {}
    }
    ui.add_space(14.0);
    ui.label(
        widgets::muted(&p, "The device needs an SSH server: open Cydia on it, search for OpenSSH and install it.")
            .size(12.5),
    );
}
