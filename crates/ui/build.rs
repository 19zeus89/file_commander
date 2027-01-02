use std::path::{Path, PathBuf};
use std::{env, fs, io};

/// The menu at the top of the screen. It is not in main.slint because a
/// `MenuBar` changes the window of the other systems even when it is not shown.
const MENU_BAR: &str = r#"
    MenuBar {
        for m in SystemMenu.menus: Menu {
            title: m.title;
            for i in m.items: MenuItem {
                title: i.title;
                checkable: i.checkable;
                checked: i.checked;
                activated => { SystemMenu.command(i.command); }
            }
        }
    }
"#;

fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        // The next one counts elements of `if` and `for` in the size of what is around them,
        // and all windows are laid out without that.
        .with_edition((1, 18))
        // The same English text always has the same translation.
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    // COMMANDER_UI=macos shows the version of macOS on other systems, for checks.
    println!("cargo:rerun-if-env-changed=COMMANDER_UI");
    let os = env::var("COMMANDER_UI").or(env::var("CARGO_CFG_TARGET_OS"));
    let dir = match os.as_deref() {
        Ok("macos") => for_macos().expect("the files of the UI cannot be copied"),
        _ => PathBuf::from("ui"),
    };
    slint_build::compile_with_config(dir.join("app.slint"), config).expect("UI does not compile");
}

/// A copy of the UI with the menu bar in the main window.
fn for_macos() -> io::Result<PathBuf> {
    println!("cargo:rerun-if-changed=ui");
    let dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("ui");
    copy(Path::new("ui"), &dir)?;
    let main = dir.join("main.slint");
    let mut text = fs::read_to_string(&main)?;
    let changes = [
        ("property <bool> system-menu: false;", "property <bool> system-menu: true;"),
        ("    // MENU BAR: here build.rs puts the menu of macOS.", MENU_BAR),
    ];
    for (from, to) in changes {
        assert_eq!(text.matches(from).count(), 1, "main.slint: {from}");
        text = text.replace(from, to);
    }
    fs::write(main, text)?;
    // The pictures of the files are not copied.
    let icons = Path::new("../icons").canonicalize()?.to_string_lossy().replace('\\', "/");
    let icons = icons.trim_start_matches("//?/");
    let file = dir.join("icons.slint");
    let text = fs::read_to_string(&file)?;
    fs::write(file, text.replace("\"../../icons/", &format!("\"{icons}/")))?;
    Ok(dir)
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        let target = to.join(item.file_name());
        if item.file_type()?.is_dir() {
            copy(&item.path(), &target)?;
        } else {
            fs::copy(item.path(), target)?;
        }
    }
    Ok(())
}
