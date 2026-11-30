//! The log viewer's section of the Settings window.
//!
//! ⚠ Keep combo boxes out of menus: pressing on a combo box's list lands
//! outside the menu, which closes it before the click completes. That is why
//! these live here.

use eframe::egui;

use crate::app::{BadgeDensity, BadgePalette, LineDisplayMode};
use crate::shared::LogPrefs;
use rust_log_view::types::FileEncoding;

pub fn show(ui: &mut egui::Ui, prefs: &mut LogPrefs) {
    let view = &mut prefs.view;
    egui::Grid::new("log_settings_grid")
        .num_columns(2)
        .spacing([18.0, 9.0])
        .show(ui, |ui| {
            ui.label("Long lines");
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut view.line_display_mode,
                    LineDisplayMode::NoWrap,
                    "Scroll",
                );
                ui.selectable_value(
                    &mut view.line_display_mode,
                    LineDisplayMode::Wrapped,
                    "Wrap",
                );
            });
            ui.end_row();

            ui.label("Wrap at");
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut view.appearance.wrap_columns)
                        .speed(1.0)
                        .range(0..=crate::ui::settings_binding::MAX_WRAP_COLUMNS),
                );
                ui.label(if view.appearance.wrap_columns == 0 {
                    "window width"
                } else {
                    "characters"
                });
            });
            ui.end_row();

            ui.label("Byte badges");
            egui::ComboBox::from_id_salt("badge_density_select")
                .selected_text(density_label(view.view_settings.badge_density))
                .show_ui(ui, |ui| {
                    for d in [
                        BadgeDensity::AlwaysVisible,
                        BadgeDensity::FocusedLineEmphasis,
                        BadgeDensity::Minimal,
                    ] {
                        ui.selectable_value(
                            &mut view.view_settings.badge_density,
                            d,
                            density_label(d),
                        );
                    }
                });
            ui.end_row();

            ui.label("Badge colors");
            egui::ComboBox::from_id_salt("badge_palette_select")
                .selected_text(palette_label(view.view_settings.badge_palette))
                .show_ui(ui, |ui| {
                    for b in [
                        BadgePalette::Adaptive,
                        BadgePalette::Warm,
                        BadgePalette::Cool,
                    ] {
                        ui.selectable_value(
                            &mut view.view_settings.badge_palette,
                            b,
                            palette_label(b),
                        );
                    }
                });
            ui.end_row();

            ui.label("Open files as");
            let encoding: &mut FileEncoding = &mut prefs.default_encoding;
            egui::ComboBox::from_id_salt("default_encoding_select")
                .selected_text(encoding.label())
                .show_ui(ui, |ui| {
                    for enc in FileEncoding::all() {
                        ui.selectable_value(encoding, *enc, enc.label());
                    }
                });
            ui.end_row();
        });
}

fn density_label(d: BadgeDensity) -> &'static str {
    match d {
        BadgeDensity::AlwaysVisible => "Always",
        BadgeDensity::FocusedLineEmphasis => "Selected line only",
        BadgeDensity::Minimal => "Minimal",
    }
}

fn palette_label(p: BadgePalette) -> &'static str {
    match p {
        BadgePalette::Adaptive => "Adaptive",
        BadgePalette::Warm => "Warm",
        BadgePalette::Cool => "Cool",
    }
}
