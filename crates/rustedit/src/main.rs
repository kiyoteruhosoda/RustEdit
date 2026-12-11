// Test code is outside the coding rules (the rules check requires this exact list).
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        clippy::struct_excessive_bools,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]
// No console window behind a release build on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Everything here is wiring. Features live in plugins.

use std::path::PathBuf;

use desk_shell::instance::{self, Claim, OpenRequest};
use desk_shell::settings::{self, Settings};
use desk_shell::{Plugin, ShellApp, ShellConfig};

const APP_NAME: &str = "RustEdit";
/// The version shown in About: the release build sets `RUSTEDIT_VERSION`
/// (0.4.<commit count>); a build by hand shows the crate's.
const VERSION: &str = match option_env!("RUSTEDIT_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
/// The name the log viewer used when it was its own app.
const OLD_APP_NAME: &str = "RustLogView";

/// What a first run starts from: wherever this machine's settings were.
fn initial_settings() -> Option<Settings> {
    let old_shell = settings::settings_path(OLD_APP_NAME);
    if old_shell.exists() {
        return Some(Settings::load(&old_shell));
    }
    plugin_log::has_old_settings().then(plugin_log::shell_settings_from_old_file)
}

fn all_plugins(config_dir: &std::path::Path) -> Vec<Box<dyn Plugin>> {
    let mut plugins = plugin_edit::plugins(config_dir);
    plugins.extend(plugin_log::plugins(false));
    plugins.push(Box::new(plugin_file_info::FileInfoPlugin::new()));
    plugins
}

/// The title bar and taskbar icon. The exe's own, for Explorer, is put in by
/// build.rs; both come from `assets/make_icon.py`.
fn window_icon() -> eframe::egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/rustedit.png"))
        .unwrap_or_default()
}

fn main() -> eframe::Result<()> {
    let open_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    // Already running: the files open as tabs there, and this launch ends.
    let request = OpenRequest::from_args(open_paths.clone());
    let listener = match instance::claim(&instance::name_for(APP_NAME), &request) {
        Ok(Claim::Handed) => return Ok(()),
        Ok(Claim::First(listener)) => Some(listener),
        // Could not tell: better a second window than none.
        Err(_) => None,
    };
    let config_dir = settings::config_dir(APP_NAME);
    let settings_path = settings::settings_path(APP_NAME);
    let initial = if settings_path.exists() {
        None
    } else {
        initial_settings()
    };
    let (width, height) = if settings_path.exists() {
        Settings::load(&settings_path).window_size
    } else {
        initial.clone().unwrap_or_default().window_size
    };
    let icon = std::sync::Arc::new(window_icon());
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([width, height])
            .with_min_inner_size([720.0, 420.0])
            .with_drag_and_drop(true)
            .with_icon(icon.clone()),
        // OpenGL, as before egui 0.34 made wgpu the default: it is what the
        // app has always shipped with, and it runs under software GL in CI.
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            let mut app = ShellApp::new(
                cc,
                ShellConfig {
                    app_name: APP_NAME,
                    version: VERSION,
                    plugins: all_plugins(&config_dir),
                    open_paths,
                    initial_settings: initial,
                    settings_path: None,
                },
            );
            // Windows split off from the first get the same icon.
            app.set_window_icon(icon);
            if let Some(listener) = listener {
                let ctx = cc.egui_ctx.clone();
                app.accept_requests(listener.serve(move || ctx.request_repaint()));
            }
            Ok(Box::new(app))
        }),
    )
}
