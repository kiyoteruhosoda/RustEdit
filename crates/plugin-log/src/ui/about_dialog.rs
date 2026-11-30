use eframe::egui;
use rust_log_view::domain::app_info::AppInfo;

#[derive(Default)]
pub struct AboutDialog {
    pub open: bool,
}

impl AboutDialog {
    pub fn show(&mut self, ctx: &egui::Context, info: &AppInfo) {
        let mut is_open = self.open;
        egui::Window::new(format!("About {}", info.name))
            .open(&mut is_open)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.label(format!("Version {}", info.version));
                ui.separator();
                ui.label(&info.description);

                if !info.authors.is_empty() {
                    ui.separator();
                    ui.label(format!("Authors: {}", info.authors.join(", ")));
                }

                if let Some(license) = &info.license {
                    ui.label(format!("License: {license}"));
                }

                if let Some(repo) = &info.repository {
                    ui.horizontal(|ui| {
                        ui.label("Repository:");
                        ui.hyperlink(repo);
                    });
                }
            });
        self.open = is_open;
    }
}
