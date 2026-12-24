//! Part of `one_app`: a toolbar icon flying out of its button, as the rocket
//! does when an update runs.

use super::*;

use desk_shell::flight::{self, FLY_AWAY};

const ICON: &str = desk_ui::icons::FILE_PLUS;

/// Where [`ICON`] was painted in one frame.
fn icons(app: &mut App) -> Vec<egui::Pos2> {
    fn collect(shape: &egui::Shape, into: &mut Vec<egui::Pos2>) {
        match shape {
            egui::Shape::Text(t) if t.galley.text() == ICON => {
                into.push(t.pos + t.galley.rect.center().to_vec2());
            }
            egui::Shape::Vec(inner) => inner.iter().for_each(|s| collect(s, into)),
            _ => {}
        }
    }
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
        ..RawInput::default()
    };
    let shell = &mut app.shell;
    let output = app.ctx.run_ui(input, |ui| shell.frame(ui));
    let mut found = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut found);
    }
    output.drop_without_applying_deltas();
    found
}

#[test]
fn the_icon_flies_up_out_of_its_button_and_is_back_afterwards() {
    let mut app = App::new();
    app.shell.set_on_toolbar("shell.new", true);
    app.frame();
    let at_rest = icons(&mut app);
    let button = *at_rest.first().expect("the button's icon");

    // On a busy machine a frame may come after it has landed: send it again.
    let flew = (0..10).any(|_| {
        flight::launch(&app.ctx, "shell.new");
        std::thread::sleep(FLY_AWAY / 2);
        icons(&mut app)
            .iter()
            .any(|at| at.x > button.x + 1.0 && at.x < button.x + 28.0 && at.y < button.y - 1.0)
    });
    assert!(flew, "never seen on its way");

    std::thread::sleep(FLY_AWAY);
    assert_eq!(icons(&mut app), at_rest);

    // Another command's flight leaves this button alone.
    flight::launch(&app.ctx, "shell.open");
    std::thread::sleep(FLY_AWAY / 2);
    assert_eq!(icons(&mut app), at_rest);
}
