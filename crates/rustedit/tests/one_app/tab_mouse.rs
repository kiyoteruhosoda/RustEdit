//! Part of `one_app`: the mouse on the tabs: the middle button closes one,
//! the wheel scrolls the row, and Ctrl+wheel steps through them.

use super::*;

/// A click of `button` at `pos`: pressed in one frame, released in the next.
fn click_with(app: &mut App, pos: egui::Pos2, button: egui::PointerButton) {
    let event = |pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    };
    app.frame_with(vec![Event::PointerMoved(pos), event(true)], Modifiers::NONE);
    app.frame_with(vec![event(false)], Modifiers::NONE);
    app.frame();
}

#[test]
fn a_middle_click_on_a_tab_closes_it() {
    let mut app = App::new();
    untitled(&mut app, 3);
    settle(&mut app);
    assert_eq!(
        app.shell.tab_titles(0),
        ["Untitled 1", "Untitled 2", "Untitled 3"]
    );
    // On the name, not the close button beside it.
    let tab = app.shell.tab_rects()[1];
    let on_name = egui::pos2(tab.left() + 12.0, tab.center().y);
    click_with(&mut app, on_name, egui::PointerButton::Middle);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 1", "Untitled 3"]);
    // The tab in front stays in front.
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 3"));

    // A secondary click does not close one.
    let tab = app.shell.tab_rects()[0];
    let on_name = egui::pos2(tab.left() + 12.0, tab.center().y);
    click_with(&mut app, on_name, egui::PointerButton::Secondary);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 1", "Untitled 3"]);
}

/// A turn of the wheel by `y` (wheel up is positive) with `modifiers` held,
/// over the text.
fn wheel(app: &mut App, unit: egui::MouseWheelUnit, y: f32, modifiers: Modifiers) {
    wheel_at(app, pos2(400.0, 300.0), unit, y, modifiers);
}

/// A turn of the wheel at `pos`.
fn wheel_at(
    app: &mut App,
    pos: egui::Pos2,
    unit: egui::MouseWheelUnit,
    y: f32,
    modifiers: Modifiers,
) {
    let event = Event::MouseWheel {
        unit,
        delta: vec2(0.0, y),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers,
    };
    app.frame_with(vec![Event::PointerMoved(pos), event], modifiers);
}

#[test]
fn the_wheel_over_the_tabs_scrolls_them_sideways() {
    let mut app = App::new();
    untitled(&mut app, 40);
    settle(&mut app);
    // The last one is in front, at the far end of the row.
    let last = app.shell.tab_rects().len() - 1;
    assert!(tab_in_view(&app, last));
    let before = app.shell.tab_rects()[0].left();
    let over_tabs = pos2(600.0, app.shell.tab_rects()[last].center().y);

    // Wheel up: back toward the start of the row, and the tab in front
    // stays the same.
    for _ in 0..10 {
        wheel_at(
            &mut app,
            over_tabs,
            egui::MouseWheelUnit::Line,
            3.0,
            Modifiers::NONE,
        );
    }
    settle(&mut app);
    let after = app.shell.tab_rects()[0].left();
    assert!(after > before + 200.0, "from {before} to {after}");
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 40"));
}

#[test]
fn ctrl_and_the_wheel_step_through_the_tabs() {
    let mut app = App::new();
    untitled(&mut app, 3);
    let line = egui::MouseWheelUnit::Line;
    let active = |app: &App| app.shell.active_title();
    assert_eq!(active(&app).as_deref(), Some("Untitled 3"));

    // Wheel up: back one tab a notch, and no further than the first.
    wheel(&mut app, line, 1.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 2"));
    wheel(&mut app, line, 2.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 1"));
    wheel(&mut app, line, 1.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 1"));

    // Wheel down: on to the next.
    wheel(&mut app, line, -1.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 2"));

    // A touchpad's small movements add up to a notch.
    let point = egui::MouseWheelUnit::Point;
    wheel(&mut app, point, -25.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 2"));
    wheel(&mut app, point, -25.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 3"));

    // Without Ctrl the wheel leaves the tabs alone.
    wheel(&mut app, line, 1.0, Modifiers::NONE);
    assert_eq!(active(&app).as_deref(), Some("Untitled 3"));
}

#[test]
fn ctrl_and_the_wheel_do_not_scroll_the_text() {
    let mut app = App::new();
    let long: String = (0..2000).map(|i| format!("line {i}\n")).collect();
    let path = app.write("long.txt", &long);
    app.open(&path);
    app.frame();
    let line = egui::MouseWheelUnit::Line;

    wheel(&mut app, line, -3.0, Modifiers::COMMAND);
    app.frame();
    assert_eq!(app.text().view().viewport().scroll_row, 0);

    // The same turn without Ctrl scrolls.
    wheel(&mut app, line, -3.0, Modifiers::NONE);
    app.frame();
    assert!(app.text().view().viewport().scroll_row > 0);
}
