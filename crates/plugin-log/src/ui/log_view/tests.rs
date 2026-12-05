use super::*;

#[test]
fn rail_position_and_line_are_inverses() {
    let total = 40_000;
    for line in [1, 2, 20_000, 39_999, 40_000] {
        let y = rail_fraction(line, total) * 800.0;
        let back = rail_line_at(y, 800.0, total);
        // One rail pixel covers 50 lines here.
        assert!(back.abs_diff(line) <= 50, "{line} came back as {back}");
    }
}

#[test]
fn rail_clicks_outside_the_rail_clamp_into_the_file() {
    assert_eq!(rail_line_at(-5.0, 800.0, 100), 1);
    assert_eq!(rail_line_at(900.0, 800.0, 100), 100);
    assert_eq!(rail_line_at(10.0, 0.0, 100), 1);
    assert_eq!(rail_line_at(10.0, 800.0, 0), 1);
}

#[test]
fn rail_bins_keep_every_hit_and_never_overflow() {
    let bins = rail_bins([1, 1, 50, 100].into_iter(), 100, 10);
    assert_eq!(bins.iter().sum::<u32>(), 4);
    assert_eq!(bins[0], 2);
    assert_eq!(bins[9], 1);
    // A line past the recorded total (file grew mid-search) stays in range.
    assert_eq!(rail_bins([500].into_iter(), 100, 10)[9], 1);
    assert!(rail_bins([1].into_iter(), 100, 0).is_empty());
}

#[test]
fn bands_travel_in_groups_tied_to_the_line_number() {
    let bands: Vec<bool> = (1..=7).map(band_of).collect();
    assert_eq!(bands, [false, false, false, true, true, true, false]);
}

#[test]
fn the_number_column_grows_with_the_file_but_not_below_its_minimum() {
    assert_eq!(gutter_digits(12), GUTTER_MIN_DIGITS);
    assert_eq!(gutter_digits(1_234_567_890), 10);
}
