use super::*;

struct Blank;

impl DocumentView for Blank {
    fn title(&self) -> String {
        "blank".into()
    }
    fn path(&self) -> Option<&Path> {
        None
    }
    fn show(&mut self, _ui: &mut egui::Ui, _take_focus: bool, _actions: &mut Actions) {}
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// A window at `at` on the screen, 400 by 300, with `tabs` tabs of 50
/// points side by side in a row 30 points tall at its top.
fn window(serial: u64, at: (f32, f32), tabs: usize) -> ShellWindow {
    let mut w = ShellWindow::new(egui::ViewportId::from_hash_of(serial));
    let inner = egui::Rect::from_min_size(egui::pos2(at.0, at.1), egui::vec2(400.0, 300.0));
    w.inner_rect = Some(inner);
    w.outer_rect = Some(inner.expand(4.0));
    w.tab_bar = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 30.0));
    for i in 0..tabs {
        w.docs.push(Box::new(Blank));
        w.tab_rects.push(egui::Rect::from_min_size(
            egui::pos2(i as f32 * 50.0, 0.0),
            egui::vec2(50.0, 30.0),
        ));
    }
    w
}

fn screen() -> egui::Rect {
    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))
}

#[test]
fn letting_go_says_the_same_thing_it_showed() {
    let src = window(1, (0.0, 0.0), 3);
    let other = window(2, (1000.0, 0.0), 2);
    let others = [(1, &other)];
    let front = src.id;
    let at = |x, y| drop_outcome(&src, &others, front, screen(), egui::pos2(x, y));

    // On its own row: the gap under the pointer.
    assert_eq!(at(10.0, 10.0), DropOutcome::Reorder { gap: 0 });
    assert_eq!(at(130.0, 10.0), DropOutcome::Reorder { gap: 3 });
    // Inside its window, off the row: nothing.
    assert_eq!(at(200.0, 200.0), DropOutcome::StayInside);
    // Over the other window's row, and over the rest of it.
    assert_eq!(
        at(1060.0, 10.0),
        DropOutcome::ToWindow { window: 1, gap: 1 }
    );
    assert_eq!(
        at(1060.0, 200.0),
        DropOutcome::ToWindow { window: 1, gap: 2 }
    );
    // Over nothing: a window of its own near the pointer, as big as this.
    match at(600.0, 500.0) {
        DropOutcome::Split { pos, size } => {
            assert!((pos - egui::pos2(600.0, 500.0)).length() < 80.0);
            assert_eq!(size, egui::vec2(400.0, 300.0));
        }
        other => panic!("expected a split, got {other:?}"),
    }
}

#[test]
fn a_windows_only_tab_has_nowhere_to_go_but_another_window() {
    let src = window(1, (0.0, 0.0), 1);
    let other = window(2, (1000.0, 0.0), 2);
    let others = [(1, &other)];
    let at = |x, y| drop_outcome(&src, &others, src.id, screen(), egui::pos2(x, y));
    assert_eq!(at(600.0, 500.0), DropOutcome::OnlyTab);
    assert_eq!(
        at(1010.0, 10.0),
        DropOutcome::ToWindow { window: 1, gap: 0 }
    );
}

#[test]
fn the_gap_marker_sits_between_tabs_and_after_the_last() {
    let tabs = window(1, (0.0, 0.0), 2).tab_rects;
    assert_eq!(gap_x(&tabs, 0), Some(-3.0));
    assert_eq!(gap_x(&tabs, 1), Some(47.0));
    assert_eq!(gap_x(&tabs, 2), Some(103.0));
    assert_eq!(gap_x(&[], 0), None);
}

#[test]
fn every_shell_command_id_is_unique() {
    let mut ids: Vec<String> = shell_commands().into_iter().map(|c| c.id).collect();
    let total = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), total);
}

#[test]
fn palette_ranks_title_prefix_above_substring() {
    let cmds = [
        CommandSpec::new("a", "Reopen file"),
        CommandSpec::new("b", "Open file"),
        CommandSpec::new("shell.open_thing", "Something"),
    ];
    assert_eq!(filter_commands(&cmds, "open"), [1, 0, 2]);
    assert_eq!(filter_commands(&cmds, "zzz"), Vec::<usize>::new());
    assert_eq!(filter_commands(&cmds, "").len(), 3);
}

#[test]
fn palette_cursor_wraps_and_survives_a_shrinking_list() {
    assert_eq!(step_cursor(2, 3, true, false), 0);
    assert_eq!(step_cursor(0, 3, false, true), 2);
    assert_eq!(step_cursor(9, 3, false, false), 2);
    assert_eq!(step_cursor(1, 0, true, false), 0);
}
