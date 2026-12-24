//! A toolbar icon flying out of its button: the rocket of "Restart to update".
//!
//! The command decides when it leaves ([`launch`]), so it flies however the
//! command was chosen, and not when the command could not run.

use std::time::{Duration, Instant};

use eframe::egui;

/// How long the icon takes to fly out of its button. A command that ends the
/// app waits this long before it does, so the flight is seen.
pub const FLY_AWAY: Duration = Duration::from_millis(500);

/// Where the command whose icon is flying is kept, with when it left. The
/// clock is the system's: each window counts egui's time from its own start.
fn key() -> egui::Id {
    egui::Id::unique("desk_shell.toolbar_flight")
}

/// Send the toolbar icon of the command `id` on its way, in every window.
pub fn launch(ctx: &egui::Context, id: &str) {
    ctx.data_mut(|d| d.insert_temp(key(), (id.to_string(), Instant::now())));
    ctx.request_repaint();
}

/// How far the icon of `id` has flown, from 0 to 1, while it is in the air.
pub(crate) fn progress(ctx: &egui::Context, id: &str) -> Option<f32> {
    let (flying, left): (String, Instant) = ctx.data(|d| d.get_temp(key()))?;
    if flying != id {
        return None;
    }
    let t = left.elapsed().as_secs_f32() / FLY_AWAY.as_secs_f32();
    if t >= 1.0 {
        return None;
    }
    ctx.request_repaint();
    Some(t)
}

/// The icon on its way up and to the right (a rocket points that way), faster
/// as it goes and fading, cut off at the button's edge.
pub(crate) fn paint(ui: &egui::Ui, button: egui::Rect, icon: &str, t: f32) {
    let gone = t * t;
    let offset = egui::vec2(button.width() * 0.7, -button.height() * 1.2) * gone;
    ui.painter().with_clip_rect(button).text(
        button.center() + offset,
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::proportional(17.0),
        ui.visuals().text_color().gamma_multiply(1.0 - gone),
    );
}
