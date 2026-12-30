//! Alt+F1 → S3 Storage: the list of storages and its dialog, with keys fed
//! into a headless `App`. With `GM_S3_TEST` (see `src/e2e.rs`) the storage
//! is also opened.

use gm_config::{Settings, StateDb};
use gm_core::gm_term::{Event, KeyChord, KeyCode, Mods, Term};
use gm_core::gm_ui::Ui;
use gm_core::{App, DbHistory, Keymap, Module};
use std::rc::Rc;

fn key(code: KeyCode) -> Event {
    Event::Key(KeyChord::new(code, Mods::NONE))
}

fn text(s: &str) -> Vec<Event> {
    s.chars().map(|c| key(KeyCode::Char(c))).collect()
}

#[test]
fn add_edit_open_delete() {
    let spec = std::env::var("GM_S3_TEST").ok();
    let v: Vec<&str> = spec.as_deref().unwrap_or("http://127.0.0.1:1/s3|key|secret|token").split('|').collect();
    let root = std::env::temp_dir().join(format!("gm-s3-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    // The saved storages go to a profile of this test.
    let profile = root.join("profile");
    gm_config::init_profile(false, Some(profile.clone()));
    let saved = || std::fs::read_to_string(profile.join("s3.toml")).unwrap();

    let mut settings = Settings::default();
    settings.panels.auto_refresh = false;
    settings.system.auto_save_setup = false;
    let db = Rc::new(StateDb::in_memory());
    let ui = Ui::new(Term::headless(100, 25), Box::new(DbHistory(db.clone())));
    let keymap = Keymap::load(&root.join("no-keymap.toml"));
    let modules: Vec<Box<dyn Module>> = vec![Box::new(mod_s3_panel::S3Panel)];
    let mut app = App::new(ui, settings, root.join("settings.toml"), db, modules, keymap, (Some(left), Some(right)));
    let mut run = |script: Vec<Event>| {
        for e in script {
            app.ui.term.push_event(e);
        }
        app.handle_event(Event::Key(KeyChord::new(KeyCode::F(1), Mods::ALT)));
        app.render().unwrap();
        app.ui.term.screen_text()
    };
    // The module's item is the last one of the drive menu.
    let open_list = [key(KeyCode::End), key(KeyCode::Enter)];

    // Add: an invalid address is refused, then corrected.
    let mut script = open_list.to_vec();
    script.push(key(KeyCode::Insert));
    for (i, field) in ["Test", "nonsense", "", v[1], v[2], "", v[3]].iter().enumerate() {
        if i > 0 {
            script.push(key(KeyCode::Tab));
        }
        script.extend(text(field));
    }
    script.extend([KeyCode::Enter, KeyCode::Enter, KeyCode::Tab].map(key));
    script.extend(vec![key(KeyCode::Delete); 12]);
    script.extend(text(v[0]));
    script.extend([KeyCode::Enter, KeyCode::Esc].map(key));
    run(script);
    let t = saved();
    assert!(t.contains("name = \"Test\"") && t.contains(&format!("endpoint = \"{}\"", v[0])), "{t}");
    assert!(!t.contains(&format!("\"{}\"", v[2])), "{t}");

    // F4 edits: a new name.
    let mut script = open_list.to_vec();
    script.push(key(KeyCode::F(4)));
    script.push(key(KeyCode::End));
    script.extend(text("-2"));
    script.extend([KeyCode::Enter, KeyCode::Esc].map(key));
    run(script);
    let t = saved();
    assert!(t.contains("name = \"Test-2\"") && t.contains(v[0]), "{t}");

    if spec.is_some() {
        let mut script = open_list.to_vec();
        script.push(key(KeyCode::Enter));
        let screen = run(script);
        assert!(screen.contains("Test-2"), "{screen}");
    }

    let mut script = open_list.to_vec();
    script.extend([KeyCode::Delete, KeyCode::Enter, KeyCode::Esc].map(key));
    run(script);
    assert!(!saved().contains("Test-2"), "{}", saved());
    let _ = std::fs::remove_dir_all(&root);
}
