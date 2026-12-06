//! Settings → Location: where the devices are, one position for the whole app. The iPhone 3GS's and iPhone 5's GPS
//! report it to iOS; the iPhone 4, the iPods and the iPad get it through Wi-Fi location (the proxy answers iOS's
//! location server request). Computers rarely have a GPS of their own, so the desktop takes typed coordinates only
//! (Android can follow the phone's). Changes go through `Model::set_location`, which tells every running device.
use super::{App, Page, icons, theme, widgets};
use eframe::egui::{self, Frame, Margin, RichText, Ui, vec2};
use lighttouch_core::location::Location;

/// The page's text fields as typed, filled from the saved position when the page opens.
#[derive(Default)]
pub struct LocationUi {
    form: Option<(String, String)>,
}

/// Open the page.
pub fn open(app: &mut App) {
    app.location.form = None;
    app.page = Page::Location;
}

/// "37.334900, -122.009000 (Apple Park)": the saved position, for the Settings row.
pub fn summary(location: Location) -> String {
    let at = format!("{:.6}, {:.6}", location.latitude, location.longitude);
    if location == Location::APPLE_PARK { format!("{at} (Apple Park)") } else { at }
}

fn fields(location: Location) -> (String, String) {
    (format!("{:.6}", location.latitude), format!("{:.6}", location.longitude))
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let p = app.palette;
    let saved = app.model.settings.location;
    let mut chosen: Option<Location> = None;
    let form = app.location.form.get_or_insert_with(|| fields(saved));
    egui::ScrollArea::vertical().id_salt("location-page").auto_shrink([false, false]).show(ui, |ui| {
        ui.add_space(18.0);
        let width = (ui.available_width() - 48.0).clamp(200.0, 640.0);
        let margin = ((ui.available_width() - width) / 2.0).max(24.0);
        Frame::new().inner_margin(Margin::symmetric(margin as i8, 0)).show(ui, |ui| {
            ui.set_max_width(width);
            ui.horizontal(|ui| {
                if widgets::icon_button(ui, &p, icons::BACK, "Back to settings").clicked() {
                    app.page = Page::Settings;
                }
                ui.label(RichText::new("Location").font(theme::headline()));
            });

            widgets::section(ui, &p, "Position");
            widgets::card(ui, &p, |ui| {
                let typed = Location::parse(&form.0, &form.1);
                widgets::setting_row(
                    ui,
                    &p,
                    icons::MAP_PIN,
                    "Position",
                    "Latitude and longitude",
                    |ui| {
                        if widgets::tonal_enabled(ui, &p, "Set", typed.is_some_and(|t| t != saved)).clicked() {
                            chosen = typed;
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut form.1)
                                .desired_width(110.0)
                                .hint_text("Longitude")
                                .margin(vec2(8.0, 6.0)),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut form.0)
                                .desired_width(96.0)
                                .hint_text("Latitude")
                                .margin(vec2(8.0, 6.0)),
                        );
                    },
                );
                widgets::setting_row(ui, &p, icons::MAP_PIN, "Apple Park", "Cupertino, the default", |ui| {
                    if widgets::tonal_enabled(ui, &p, "Go there", saved != Location::APPLE_PARK).clicked() {
                        chosen = Some(Location::APPLE_PARK);
                    }
                });
            });
            if !form.0.trim().is_empty() && Location::parse(&form.0, &form.1).is_none() {
                note(ui, &p, "Latitude -90 to 90, longitude -180 to 180.");
            }
            note(
                ui,
                &p,
                "Used by every device, including the iPhone 3GS, iPhone 4 and iPhone 5. If an app can't find it, turn on \
                 Location Services in the device's Settings app.",
            );
            // Apple retired the servers iOS 6 and 7 Maps load from (docs/NETWORK.md); the position still reaches them.
            note(
                ui,
                &p,
                "Apple Maps on iOS 6 and 7 shows an empty grid: Apple has shut down its servers. Maps on iOS 4 and 5 \
                 (Google) and on the iPhone 5 still loads.",
            );
        });
        ui.add_space(24.0);
    });
    if let Some(location) = chosen {
        app.location.form = Some(fields(location));
        app.model.set_location(location);
    }
}

fn note(ui: &mut Ui, p: &theme::Palette, text: &str) {
    Frame::new().inner_margin(Margin { left: 18, right: 18, top: 8, bottom: 0 }).show(ui, |ui| {
        ui.label(widgets::muted(p, text).size(12.5));
    });
}
