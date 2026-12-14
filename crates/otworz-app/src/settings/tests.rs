use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::channel::mpsc::{Sender, channel};

use super::*;

/// As `change` makes it.
fn new_saver(path: PathBuf, notes: Sender<String>) -> Arc<Saver<Settings>> {
    let write = move |io: &IoCtx, settings| {
        write(io, &path, settings).map_err(|e| format!("cannot save the settings: {e}"))
    };
    Saver::spawn("settings", notes, write).unwrap()
}

/// A new folder for one test, removed after it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("otworz-settings-{}-{number}-{name}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const LIGHT_15: Settings = Settings {
    theme: ThemeName::Light,
    font_size: 15,
    soft_wrap: true,
    tab_width: DEFAULT_TAB_WIDTH,
    indent_with_spaces: false,
    show_whitespace: false,
};

// covers: FR-UI-3
#[test]
fn the_sizes_at_the_default_font_size_are_the_old_ones() {
    let metrics = Settings::default().metrics();
    assert_eq!(metrics.font_size, 13.);
    assert_eq!(metrics.line_height, 18.);
    assert_eq!(metrics.char_width, 8.);
    for size in MIN_FONT_SIZE..=MAX_FONT_SIZE {
        let metrics = Metrics::new(size);
        assert!(metrics.line_height > metrics.font_size, "{size}");
        assert!(metrics.char_width >= metrics.font_size * 0.6, "{size}");
    }
}

// covers: FR-UI-3
#[test]
fn reads_what_it_knows_and_keeps_defaults_for_the_rest() {
    assert_eq!(Settings::parse(""), Settings::default());
    let text = "# mine\ntheme = \"light\"  # for the day\nfont_size = 15\nother = 1\n";
    assert_eq!(Settings::parse(text), LIGHT_15);
    assert_eq!(
        Settings::parse("theme='Light'\r\nfont_size=15\r\n"),
        LIGHT_15
    );
    assert_eq!(
        Settings::parse("\"theme\" = \"light\""),
        LIGHT_15.with_size(13)
    );
    // Mistakes keep the default of that line only.
    let wrong = "theme = \"blue\"\nfont_size = 15\n";
    assert_eq!(Settings::parse(wrong), Settings::default().with_size(15));
    assert_eq!(Settings::parse("font_size = \"big\""), Settings::default());
    assert_eq!(Settings::parse("font_size = -3"), Settings::default());
    // Out of range is as near as it can be.
    assert_eq!(Settings::parse("font_size = 1").font_size, MIN_FONT_SIZE);
    assert_eq!(
        Settings::parse("font_size = 99999999999").font_size,
        MAX_FONT_SIZE
    );
    // In a table, or commented out, it is not ours.
    assert_eq!(
        Settings::parse("[editor]\ntheme = \"light\""),
        Settings::default()
    );
    assert_eq!(Settings::parse("# theme = \"light\""), Settings::default());
}

/// Soft wrap is on unless the file turns it off (ADR-0033).
// covers: FR-VIEW-6, FR-UI-3
#[test]
fn soft_wrap_is_on_by_default() {
    assert!(Settings::default().soft_wrap);
    assert!(!Settings::parse("soft_wrap = false\n").soft_wrap);
    assert!(Settings::parse("soft_wrap = true").soft_wrap);
    assert!(
        Settings::parse("soft_wrap = \"no\"").soft_wrap,
        "a mistake keeps it"
    );
}

// covers: FR-EDIT-8, FR-UI-3
#[test]
fn tab_width_and_indent_with_spaces_have_defaults_and_bounds() {
    let def = Settings::default();
    assert_eq!(def.tab_width, 4);
    assert!(!def.indent_with_spaces);
    assert_eq!(
        Settings::parse("tab_width = 2\nindent_with_spaces = true\n"),
        Settings {
            tab_width: 2,
            indent_with_spaces: true,
            ..def
        }
    );
    assert_eq!(Settings::parse("tab_width = 0").tab_width, MIN_TAB_WIDTH);
    assert_eq!(Settings::parse("tab_width = 99").tab_width, MAX_TAB_WIDTH);
    assert_eq!(Settings::parse("tab_width = \"four\"").tab_width, 4);
    assert!(!Settings::parse("indent_with_spaces = \"yes\"").indent_with_spaces);
}

// covers: FR-UI-3
#[test]
fn writing_changes_only_its_own_lines() {
    let new = LIGHT_15.written_into("");
    assert!(new.starts_with("# Otworz settings."), "{new}");
    assert!(
        new.ends_with("\ntheme = \"light\"\nfont_size = 15\nsoft_wrap = true\ntab_width = 4\nindent_with_spaces = false\nshow_whitespace = false\n"),
        "{new}"
    );

    let old = "# mine\ntheme = \"dark\"   # at night\nwrap = true\n\n[colors]\nfont_size = 3\n";
    assert_eq!(
        LIGHT_15.written_into(old),
        "# mine\ntheme = \"light\"   # at night\nwrap = true\n\nfont_size = 15\nsoft_wrap = true\ntab_width = 4\nindent_with_spaces = false\nshow_whitespace = false\n[colors]\nfont_size = 3\n",
    );
    let old = "wrap = true\r\nfont_size = 12\r\n";
    assert_eq!(
        LIGHT_15.written_into(old),
        "wrap = true\r\nfont_size = 15\r\ntheme = \"light\"\r\nsoft_wrap = true\r\ntab_width = 4\r\nindent_with_spaces = false\r\nshow_whitespace = false\r\n",
    );
    // No newline at the end.
    assert_eq!(
        LIGHT_15.written_into("wrap = true"),
        "wrap = true\ntheme = \"light\"\nfont_size = 15\nsoft_wrap = true\ntab_width = 4\nindent_with_spaces = false\nshow_whitespace = false\n"
    );
    // What it writes, it reads.
    for (theme, soft_wrap) in ThemeName::ALL
        .into_iter()
        .flat_map(|t| [(t, true), (t, false)])
    {
        for font_size in MIN_FONT_SIZE..=MAX_FONT_SIZE {
            let settings = Settings {
                theme,
                font_size,
                soft_wrap,
                tab_width: 2,
                indent_with_spaces: !soft_wrap,
                show_whitespace: soft_wrap,
            };
            for old in ["", "theme = \"dark\"\n# x\n[t]\na = 1\n"] {
                let text = settings.written_into(old);
                assert_eq!(Settings::parse(&text), settings, "{text}");
                assert_eq!(settings.written_into(&text), text);
            }
        }
    }
}

// covers: FR-UI-3
#[test]
fn saves_into_a_new_folder_and_reads_it_back() {
    let folder = Folder::new("new");
    let path = folder.0.join("Otworz").join("settings.toml");
    let loaded =
        |path: &Path| futures::executor::block_on(load(Some(path.to_owned())).unwrap()).unwrap();
    assert_eq!(loaded(&path), Ok(Settings::default()));

    write(&IoCtx::for_background_thread(), &path, LIGHT_15).unwrap();
    assert_eq!(loaded(&path), Ok(LIGHT_15));
    fs::write(&path, "wrap = true # mine\n").unwrap();
    write(&IoCtx::for_background_thread(), &path, LIGHT_15).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("wrap = true # mine\n"), "{text}");
    assert_eq!(loaded(&path), Ok(LIGHT_15));
    // Nothing is left behind.
    let names: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
    assert_eq!(names.len(), 1);
}

// covers: FR-UI-3
#[test]
fn a_file_it_cannot_read_is_not_overwritten() {
    let folder = Folder::new("unreadable");
    let path = folder.0.join("settings.toml");
    let loaded =
        |path: &Path| futures::executor::block_on(load(Some(path.to_owned())).unwrap()).unwrap();
    let not_utf8 = b"theme = \"light\"\n\xff\n";
    fs::write(&path, not_utf8).unwrap();
    assert!(loaded(&path).unwrap_err().contains("not UTF-8"));
    assert!(write(&IoCtx::for_background_thread(), &path, LIGHT_15).is_err());
    assert_eq!(fs::read(&path).unwrap(), not_utf8);

    let large = vec![b'#'; MAX_FILE as usize + 1];
    fs::write(&path, &large).unwrap();
    assert!(loaded(&path).unwrap_err().contains("larger than"));
    assert!(write(&IoCtx::for_background_thread(), &path, LIGHT_15).is_err());
    assert_eq!(fs::read(&path).unwrap(), large);
}

// covers: FR-UI-3
#[cfg(unix)]
#[test]
fn a_linked_file_stays_linked() {
    let folder = Folder::new("link");
    let target = folder.0.join("dotfiles-settings.toml");
    let link = folder.0.join("settings.toml");
    fs::write(&target, "# kept in git\n").unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    write(&IoCtx::for_background_thread(), &link, LIGHT_15).unwrap();
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let text = fs::read_to_string(&target).unwrap();
    assert!(
        text.starts_with("# kept in git\ntheme = \"light\""),
        "{text}"
    );
}

// covers: FR-UI-3
#[test]
fn the_newest_settings_end_up_on_the_disk() {
    let folder = Folder::new("saver");
    let path = folder.0.join("settings.toml");
    let (notes, mut received) = channel(1);
    let saver = new_saver(path.clone(), notes);
    for font_size in MIN_FONT_SIZE..=MAX_FONT_SIZE {
        saver.save(LIGHT_15.with_size(font_size));
    }
    saver.wait(Duration::from_secs(10));
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(Settings::parse(&text), LIGHT_15.with_size(MAX_FONT_SIZE));
    assert!(received.try_recv().is_err(), "no problem was reported");

    // A folder where the file should be cannot be written, and says so.
    let (notes, mut received) = channel(1);
    let saver = new_saver(folder.0.clone(), notes);
    saver.save(LIGHT_15);
    saver.wait(Duration::from_secs(10));
    let note = received.try_recv().unwrap();
    assert!(note.starts_with("cannot save the settings"), "{note}");
}

impl Settings {
    fn with_size(self, font_size: u8) -> Self {
        Self { font_size, ..self }
    }
}
