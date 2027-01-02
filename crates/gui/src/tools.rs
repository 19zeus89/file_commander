//! What all separate windows have in common, and the settings.

use crate::app::{later, theme_index, App, Child};
use crate::rows::NAME_LENGTHS;
use crate::thumbs::SIZES;
use crate::viewer::forget;
use commander_core::config::{After, DateFormat, MenuKind, Settings, SizeFormat, Theme, LINE, QUICK_ACTIONS};
use commander_core::{i18n, programs, threads, tr};
use commander_ui::{
    ProgramInfo, QuickChoice, SettingsForm, SettingsWindow,
};
use slint::{ComponentHandle, ModelRc, Model, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// The parts that all windows have in common: registration, theme, closing.
macro_rules! window {
    ($name:ident, $win:ty, $size:expr, |$this:ident| $on_close:block) => {
        impl Child for $name {
            fn close(&self) {
                let $this = self;
                $on_close
                let _ = self.win.hide();
            }
            fn window(&self) -> &slint::Window {
                self.win.window()
            }
            fn restyle(&self, app: &App) {
                crate::dress!(app, self.win);
            }
        }

        impl $name {
            fn show(self: Rc<Self>, app: &Rc<App>) {
                let (me, weak) = (Rc::downgrade(&self), Rc::downgrade(app));
                let leave = Rc::new(move || {
                    if let (Some(me), Some(app)) = (me.upgrade(), weak.upgrade()) {
                        forget(&app, &me);
                    }
                });
                let l = leave.clone();
                self.win.on_leave(move || l());
                self.win.window().on_close_requested(move || {
                    leave();
                    slint::CloseRequestResponse::HideWindow
                });
                crate::dress!(app, self.win);
                crate::place::place(self.win.window(), Some(app.win.window()), $size);
                #[cfg(all(unix, not(target_os = "macos")))]
                crate::modifiers::watch(self.win.window());
                if let Err(e) = self.win.show() {
                    return app.error(e.to_string());
                }
                // The title bar can be coloured only when the window exists.
                crate::dress!(app, self.win);
                app.windows.borrow_mut().push(self);
            }
        }
    };
}

macro_rules! new_window {
    ($app:expr, $win:ident) => {
        match $win::new() {
            Ok(w) => w,
            Err(e) => return $app.error(e.to_string()),
        }
    };
}

pub(crate) use {new_window, window};

// ---------------------------------------------------------------- Settings

pub struct SettingsTool {
    pub win: SettingsWindow,
    pub setup: crate::setup::Setup,
    programs: RefCell<Vec<ProgramInfo>>,
    filter: RefCell<String>,
}

window!(SettingsTool, SettingsWindow, (900, 710), |_this| {});

/// The choices of the settings for the history.
const HISTORY_DAYS: [u32; 5] = [0, 7, 30, 90, 365];
/// Choices for the side of the icons in the panels.
const ICON_SIZES: [u32; 7] = [16, 20, 24, 32, 40, 48, 64];

/// The settings as the window shows them.
fn form(s: &Settings) -> SettingsForm {
    SettingsForm {
        theme: theme_index(s.theme),
        language: match i18n::languages().iter().position(|l| l.code == s.language) {
            Some(i) => i as i32 + 1,
            None => 0,
        },
        size_format: (s.size_format == SizeFormat::Bytes) as i32,
        show_hidden: s.show_hidden,
        dots: match s.show_dots {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        },
        date_format: (s.date_format == DateFormat::Regional) as i32,
        thumb_size: (0..SIZES.len()).min_by_key(|&i| SIZES[i].abs_diff(s.thumb_size)).unwrap() as i32,
        natural_sort: s.natural_sort,
        case_sensitive: s.case_sensitive_sort,
        trash: s.delete_to_trash,
        confirm_delete: s.confirm_delete,
        confirm_copy: s.confirm_copy,
        after_command: s.after_command as i32,
        back_to_panel: s.back_to_panel,
        drag_moves: s.drag_moves.unwrap_or(false) as i32,
        context_menu: s.context_menu as i32,
        letters_search: s.letters_search,
        single_click: s.single_click_open,
        space_view: s.space_view,
        command_line: s.show_command_line,
        function_keys: s.show_function_keys,
        drive_bar: s.show_drive_bar,
        home: s.show_home,
        attributes: s.show_attributes,
        whole_names: s.brief_whole_names.min(255) as i32,
        // A length written into the file by hand is shown as the nearest one.
        name_length: match s.brief_name_length {
            0 => 0,
            n => (1..NAME_LENGTHS.len()).min_by_key(|&i| NAME_LENGTHS[i].abs_diff(n)).unwrap() as i32,
        },
        editor_kind: match s.editor.trim() {
            "" => 0,
            programs::SYSTEM => 1,
            _ => 2,
        },
        editor: if s.editor.trim() == programs::SYSTEM { "".into() } else { s.editor.as_str().into() },
        viewer: s.viewer.as_str().into(),
        font_size: s.font_size.round() as i32,
        // The nearest one, as above.
        icon_size: (0..ICON_SIZES.len()).min_by_key(|&i| ICON_SIZES[i].abs_diff(s.icon_size)).unwrap() as i32,
        title_commands: s.title_commands,
        threads_kind: match s.threads {
            0 => 2,
            1 => 0,
            _ => 1,
        },
        // As above.
        history: match s.history_days {
            0 => 0,
            n => (1..HISTORY_DAYS.len()).min_by_key(|&i| HISTORY_DAYS[i].abs_diff(n)).unwrap() as i32,
        },
        threads: match s.threads {
            0 | 1 => threads::available(),
            n => n.min(threads::available()),
        } as i32,
    }
}

impl SettingsTool {
    /// Everything again after the settings have been replaced.
    pub fn reload(&self, app: &App) {
        let settings = app.cfg.borrow().settings.clone();
        self.win.set_form(form(&settings));
        self.show_quick(app, &settings.quick_actions);
        self.texts(app);
    }
}

pub fn open_settings(app: &Rc<App>, page: i32) {
    let win = new_window!(app, SettingsWindow);
    win.set_form(form(&app.cfg.borrow().settings));
    win.set_page(page);
    win.set_max_threads(threads::available() as i32);
    // There is little room for it: a new line begins after a whole name.
    let place = commander_core::config::Config::dir().display().to_string();
    let parts: Vec<_> = place.split_inclusive(std::path::MAIN_SEPARATOR).collect();
    win.set_config_path(parts.join("\u{200b}").into());
    let t = Rc::new(SettingsTool { win, setup: Default::default(), programs: Default::default(), filter: Default::default() });
    t.show_quick(app, &app.cfg.borrow().settings.quick_actions);
    t.texts(app);
    t.connect_setup(app);
    let (me, a) = (Rc::downgrade(&t), Rc::downgrade(app));
    t.win.on_open_config(move || {
        let (Some(me), Some(app)) = (me.upgrade(), a.upgrade()) else { return };
        // The window would stand before what it has opened.
        forget(&app, &me);
        app.open_settings_folder();
    });
    let (me, a) = (Rc::downgrade(&t), Rc::downgrade(app));
    let change = move |f: Box<dyn FnOnce(&mut Vec<String>)>| {
        let me = me.clone();
        later(&a.upgrade().unwrap(), move |app| {
            let Some(me) = me.upgrade() else { return };
            let quick = me.win.get_quick();
            // The box of a chosen one may have been cleared just now.
            let mut chosen = app.cfg.borrow().settings.quick_actions.clone();
            chosen.retain(|c| quick.iter().any(|q| q.name == c.as_str()));
            f(&mut chosen);
            app.cfg.borrow_mut().settings.quick_actions = chosen.clone();
            me.show_quick(app, &chosen);
            me.apply(app);
        });
    };
    let c = change.clone();
    let me = Rc::downgrade(&t);
    t.win.on_quick_toggled(move |i| {
        let Some(q) = me.upgrade().and_then(|me| me.win.get_quick().row_data(i as usize)) else { return };
        // The chosen ones are the first in the list.
        c(Box::new(move |chosen| match (i as usize) < chosen.len() {
            true => drop(chosen.remove(i as usize)),
            false => chosen.push(q.name.to_string()),
        }));
    });
    let c = change.clone();
    t.win.on_quick_line(move || c(Box::new(|chosen| chosen.push(LINE.into()))));
    let c = change.clone();
    t.win.on_quick_reset(move || c(Box::new(|chosen| *chosen = QUICK_ACTIONS.map(String::from).to_vec())));
    t.win.on_quick_moved(move |i, by| {
        change(Box::new(move |chosen| {
            let (from, to) = (i as usize, (i + by) as usize);
            if from < chosen.len() && to < chosen.len() {
                chosen.swap(from, to);
            }
        }));
    });
    let me = Rc::downgrade(&t);
    t.win.on_filter_programs(move |text| {
        if let Some(me) = me.upgrade() {
            me.filter.replace(text.trim().to_lowercase());
            me.show_programs();
        }
    });
    let me = Rc::downgrade(&t);
    let find = || (programs::system_name(), programs::installed());
    crate::app::background(find, move |_, (system, all)| {
        let Some(me) = me.upgrade() else { return };
        me.win.set_system_editor(system.unwrap_or_default().into());
        me.programs.replace(all.into_iter().map(program_info).collect());
        me.win.set_programs_ready(true);
        me.show_programs();
    });
    let (me, a) = (Rc::downgrade(&t), Rc::downgrade(app));
    t.win.on_changed(move || {
        let me = me.clone();
        // The lists that are being rebuilt are still handling the event.
        later(&a.upgrade().unwrap(), move |app| {
            if let Some(me) = me.upgrade() {
                me.apply(app);
            }
        });
    });
    t.show(app);
}

fn program_info(p: programs::Program) -> ProgramInfo {
    // Programs from the store have no file.
    let store = p.command.contains("shell:AppsFolder");
    let place = if store { "Microsoft Store" } else { p.command.trim_matches('"') };
    ProgramInfo { name: p.name.into(), place: place.into(), command: p.command.into() }
}

impl SettingsTool {
    /// The chosen actions come first, in their order.
    pub fn show_quick(&self, app: &App, chosen: &[String]) {
        let own = app.cfg.borrow().programs.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        let known: Vec<&str> = crate::commands::QUICK.iter().copied().chain(own.iter().map(String::as_str)).collect();
        let on = chosen.iter().map(String::as_str).filter(|c| *c == LINE || known.contains(c)).map(|n| (n, true));
        let off = known.iter().filter(|k| !chosen.iter().any(|c| c == *k)).map(|n| (*n, false));
        let row = |(name, on): (&str, bool)| QuickChoice {
            name: name.into(),
            title: app.short_title(name).into(),
            on,
        };
        self.win.set_quick(model(on.chain(off).map(row).collect()));
    }

    fn show_programs(&self) {
        let filter = self.filter.borrow();
        let fits = |p: &&ProgramInfo| p.name.to_lowercase().contains(&*filter);
        self.win.set_programs(model(self.programs.borrow().iter().filter(fits).cloned().collect()));
    }

    /// Strings that come from the program and not from the markup.
    pub fn texts(&self, app: &App) {
        let mut languages = vec![SharedString::from(tr("Like in the system"))];
        languages.extend(i18n::languages().iter().map(|l| SharedString::from(&l.name)));
        self.win.set_languages(model(languages));
        let lengths = NAME_LENGTHS.iter().map(|&n| match n {
            0 => tr("By the average in the folder").into(),
            n => tr("Up to {} characters").replace("{}", &n.to_string()).into(),
        });
        self.win.set_name_lengths(model(lengths.collect::<Vec<SharedString>>()));
        let sizes = ICON_SIZES.map(|n| SharedString::from(match n {
            16 => format!("16 × 16 ({})", tr("usual")),
            n => format!("{n} × {n}"),
        }));
        self.win.set_icon_sizes(model(sizes.to_vec()));
        self.win.set_thumb_sizes(model(SIZES.map(|n| SharedString::from(format!("{n} × {n}"))).to_vec()));
        self.show_date();
        self.win.set_title_key(app.key_of("Palette").into());
        self.win.set_home_sign(if cfg!(windows) { "" } else { "~" }.into());
        let most = format!("{} ({})", tr("As many as possible"), threads::available());
        let kinds = [tr("Only one thread"), tr("A given number"), most];
        self.win.set_thread_kinds(model(kinds.map(SharedString::from).to_vec()));
        self.show_setup(app);
    }

    fn show_date(&self) {
        let now = commander_core::format::date(Some(std::time::SystemTime::now()));
        self.win.set_date_sample(now.into());
    }

    pub fn apply(&self, app: &Rc<App>) {
        let f = self.win.get_form();
        let language = {
            let s = &mut app.cfg.borrow_mut().settings;
            let old = s.language.clone();
            s.theme = match f.theme {
                1 => Theme::Light,
                2 => Theme::Dark,
                _ => Theme::System,
            };
            s.language = match f.language {
                n if n > 0 => i18n::languages()[(n - 1) as usize].code.clone(),
                _ => "auto".into(),
            };
            s.size_format = if f.size_format == 1 { SizeFormat::Bytes } else { SizeFormat::Human };
            s.show_hidden = f.show_hidden;
            s.show_dots = match f.dots {
                0 => None,
                n => Some(n == 1),
            };
            s.date_format = if f.date_format == 1 { DateFormat::Regional } else { DateFormat::Fixed };
            if f.thumb_size != form(s).thumb_size {
                s.thumb_size = SIZES.get(f.thumb_size as usize).copied().unwrap_or(128);
            }
            s.natural_sort = f.natural_sort;
            s.case_sensitive_sort = f.case_sensitive;
            s.delete_to_trash = f.trash;
            s.confirm_delete = f.confirm_delete;
            s.confirm_copy = f.confirm_copy;
            s.after_command = match f.after_command {
                1 => After::Wait,
                2 => After::Close,
                _ => After::Stay,
            };
            s.back_to_panel = f.back_to_panel;
            if s.drag_moves.unwrap_or(false) != (f.drag_moves == 1) {
                s.drag_moves = Some(f.drag_moves == 1);
            }
            s.context_menu = match f.context_menu {
                0 => MenuKind::Own,
                1 => MenuKind::Combined,
                _ => MenuKind::System,
            };
            s.letters_search = f.letters_search;
            s.single_click_open = f.single_click;
            s.space_view = f.space_view;
            s.show_command_line = f.command_line;
            s.show_function_keys = f.function_keys;
            s.show_drive_bar = f.drive_bar;
            s.show_home = f.home;
            s.show_attributes = f.attributes;
            s.brief_whole_names = f.whole_names.clamp(8, 255) as usize;
            s.brief_name_length = NAME_LENGTHS.get(f.name_length as usize).copied().unwrap_or(0);
            s.editor = match f.editor_kind {
                0 => String::new(),
                1 => programs::SYSTEM.into(),
                _ => f.editor.trim().into(),
            };
            s.viewer = f.viewer.trim().into();
            s.font_size = f.font_size.clamp(9, 24) as f32;
            // A size written into the file by hand stays until another one is chosen.
            if f.icon_size != form(s).icon_size {
                s.icon_size = ICON_SIZES.get(f.icon_size as usize).copied().unwrap_or(16);
            }
            s.title_commands = f.title_commands;
            s.threads = match f.threads_kind {
                0 => 1,
                1 => f.threads.max(1) as usize,
                _ => 0,
            };
            if f.history != form(s).history {
                s.history_days = HISTORY_DAYS.get(f.history as usize).copied().unwrap_or(30);
            }
            old != s.language
        };
        app.apply_settings();
        self.show_date();
        if language {
            self.texts(app);
        }
        app.save();
    }
}
