use super::*;

fn store() -> Store {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "forzac-settings-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    Store::open(dir.join("state"))
}

#[test]
fn defaults_follow_the_system_theme() {
    let s = Settings::default();
    assert_eq!((s.theme_index(false), s.theme_index(true)), (0, 2), "Light, or Dark on a dark desktop");
    let style = s.page_style(1200.0, 900.0);
    assert_eq!((style.text_size, style.line_height, style.justify, style.family), (20.0, 1.62, true, Family::PtSerif));
    assert!((style.text_width() - 680.0).abs() < 0.01, "34 em");
}

#[test]
fn settings_round_trip_and_unknown_values_fall_back() {
    let mut store = store();
    let mut s = Settings::default();
    s.step(Setting::Font, 1, false);
    s.step(Setting::Spacing, 1, false);
    s.step(Setting::Size, 1, false);
    s.step(Setting::Align, 1, false);
    s.step(Setting::Margins, -1, false);
    s.step(Setting::Turning, 1, false);
    assert_eq!(s.theme, None, "the theme still follows the system");
    s.save(&mut store).unwrap();
    let loaded = Settings::load(&store);
    assert_eq!(loaded, s);
    assert_eq!(
        (loaded.family, loaded.spacing, loaded.size, loaded.align, loaded.margins, loaded.turning),
        (Family::Literata, Spacing::Loose, 3, Align::Left, Margins::Narrow, Turning::Scroll)
    );

    store.set_settings(&[("font", "comic-sans".into()), ("spacing", "huge".into()), ("text-size", "13".into())]).unwrap();
    let loaded = Settings::load(&store);
    assert_eq!((loaded.family, loaded.spacing, loaded.size), (Family::PtSerif, Spacing::Normal, DEFAULT_SIZE));
}

#[test]
fn choosing_a_theme_starts_from_the_one_shown() {
    let mut s = Settings::default();
    s.step(Setting::Theme, 1, true); // Dark shown → the next is Dawn
    assert_eq!(s.theme, Some(3));
    assert_eq!(s.theme_index(false), 3, "chosen: no longer follows the system");
    let mut size = Settings::default();
    for _ in 0..20 {
        size.step(Setting::Size, 1, false);
    }
    assert_eq!(size.text_size(), 30.0, "sizes stop at the ends");
}

#[test]
fn margins_change_the_column() {
    let mut s = Settings::default();
    let medium = s.page_style(1600.0, 900.0).text_width();
    s.margins = Margins::Narrow;
    let narrow = s.page_style(1600.0, 900.0).text_width();
    s.margins = Margins::Wide;
    let wide = s.page_style(1600.0, 900.0).text_width();
    assert!(narrow > medium && medium > wide, "{narrow} {medium} {wide}");
    // A narrow window: the share of its width decides (as on Android, 4 / 7 / 13 %).
    for (margins, margin) in [(Margins::Narrow, 20.0), (Margins::Medium, 35.0), (Margins::Wide, 65.0)] {
        s.margins = margins;
        assert!((s.page_style(500.0, 900.0).margin_h - margin).abs() < 0.01, "{margins:?}");
    }
    // A wide one: the measure, 34 em at 20 px in a 1000 px window.
    s.margins = Margins::Medium;
    assert!((s.page_style(1000.0, 1200.0).margin_h - 160.0).abs() < 0.01);
}

#[test]
fn a_wide_window_shows_a_spread() {
    let mut s = Settings::default();
    assert!(s.spread(1440.0, 900.0), "a full-screen 13-inch MacBook at 20 px");
    let page = s.page_style(1440.0, 900.0);
    assert_eq!(page.width, 720.0);
    assert!(page.spread, "a spread's page");
    assert!((page.text_width() - 619.2).abs() < 0.01, "31 em between the least margins, 7 % of the page each");
    s.step(Setting::Size, 2, false);
    assert_eq!(s.text_size(), 24.0);
    assert!(!s.spread(1440.0, 900.0), "26 em halves");
    assert_eq!(s.page_style(1440.0, 900.0).width, 1440.0);
    assert!(!s.page_style(1440.0, 900.0).spread);
    let s = Settings::default();
    assert!(!s.spread(900.0, 1440.0), "taller than wide");
    assert!(!Settings { turning: Turning::Scroll, ..s }.spread(1920.0, 1080.0), "Scroll is one column");
    for turning in [Turning::Cover, Turning::Curl] {
        assert!(Settings { turning, ..s }.spread(1920.0, 1080.0), "pages as in Slide");
    }
    assert_eq!(s.note_style(1440.0).width, 1440.0);
    assert_eq!(s.spread_inset(1440.0, 900.0), 0.0, "the least margins: nothing to move");
    let margin = s.page_style(1920.0, 1080.0).margin_h;
    let inset = s.spread_inset(1920.0, 1080.0);
    assert!((2.0 * (margin - inset) - (margin + inset)).abs() < 0.01, "the gutter as wide as an outer margin");
    assert_eq!(s.spread_inset(1080.0, 1920.0), 0.0);
    assert_eq!(s.table_style(1.0).width, 100_000.0);
}

#[test]
fn a_computer_steps_over_the_turnings_it_does_not_have() {
    let mut s = Settings::default();
    s.step(Setting::Turning, 1, false);
    assert_eq!(s.turning, Turning::Scroll);
    s.step(Setting::Turning, 1, false);
    assert_eq!(s.turning, Turning::Slide);
}

#[test]
fn cover_and_curl_are_kept() {
    let mut store = store();
    for turning in [Turning::Cover, Turning::Curl] {
        Settings { turning, ..Settings::default() }.save(&mut store).unwrap();
        assert_eq!(Settings::load(&store).turning, turning);
    }
}

#[test]
fn a_phone_has_androids_sizes() {
    let mut s = Settings::defaults(Sizes::Phone);
    assert_eq!(s.text_size(), 18.0, "Android's default");
    for _ in 0..20 {
        s.step(Setting::Size, 1, false);
    }
    assert_eq!(s.text_size(), 24.0, "a phone's sizes stop at 24");
    for _ in 0..20 {
        s.step(Setting::Size, -1, false);
    }
    assert_eq!(s.text_size(), 15.0);
    assert_eq!(Settings::defaults(Sizes::Computer), Settings::default());
}

#[test]
fn a_remembered_size_does_not_jump_on_the_other_scale() {
    let mut store = store();
    let mut on = |px: &str, sizes: Sizes| {
        store.set_setting("text-size", px).unwrap();
        Settings::load_with(&store, sizes).text_size()
    };
    for px in ["16", "18", "20", "22", "24"] {
        assert_eq!(on(px, Sizes::Phone).to_string(), px, "a size of both scales stays");
    }
    assert_eq!((on("27", Sizes::Phone), on("30", Sizes::Phone)), (24.0, 24.0), "the computer's largest");
    assert_eq!((on("15", Sizes::Computer), on("17", Sizes::Computer)), (16.0, 16.0), "the smaller of two");
    assert_eq!(on("13", Sizes::Phone), 18.0, "no scale's size: the default");
    // A phone's size saved and loaded again.
    let mut s = Settings::defaults(Sizes::Phone);
    s.step(Setting::Size, -1, false);
    s.save(&mut store).unwrap();
    assert_eq!(Settings::load_with(&store, Sizes::Phone), s);
    assert_eq!(store.setting("text-size"), Some("17"));
}

#[test]
fn tts_speed_round_trips_and_clamps() {
    let mut store = store();
    let mut s = Settings::default();
    assert_eq!(s.tts_speed(), 1.0);
    assert_eq!(s.tts_speed_label(), "1.0×");

    s.step_tts_speed(1);
    assert_eq!(s.tts_speed(), 1.25);
    assert_eq!(s.tts_speed_label(), "1.25×");
    s.save(&mut store).unwrap();
    assert_eq!(Settings::load(&store).tts_speed(), 1.25);

    for _ in 0..10 {
        s.step_tts_speed(1);
    }
    assert_eq!(s.tts_speed(), 2.0);
    for _ in 0..10 {
        s.step_tts_speed(-1);
    }
    assert_eq!(s.tts_speed(), 0.8);

    store.set_setting("tts-speed", "9.5").unwrap();
    assert_eq!(Settings::load(&store).tts_speed(), 1.0, "unknown speed falls back to default");
}
