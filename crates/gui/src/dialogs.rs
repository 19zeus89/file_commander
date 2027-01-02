//! Dialogs inside the main window and short menus.

use crate::app::App;
use commander_core::drives::has_letter;
use commander_core::keyboard::starts_with;
use commander_core::ops::Side;
use commander_core::tr;
use commander_ui::{DialogSide, DialogState, Field, FieldKind, FlyoutState, MenuItemInfo, QuickAction};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::path::Path;
use std::rc::Rc;

type Done = Box<dyn FnOnce(&Rc<App>, Reply)>;

pub struct Dialog {
    pub title: String,
    pub message: String,
    pub report: String,
    /// Two things beside each other.
    pub sides: Vec<Side>,
    pub buttons: Vec<String>,
    pub danger: bool,
    pub width: f32,
    pub fields: Vec<Field>,
    pub done: Option<Done>,
    /// Makes the other fields fit the one that has been changed.
    pub follow: Option<Rc<dyn Fn(&mut [Field])>>,
}

/// What the user entered.
pub struct Reply {
    pub button: usize,
    pub fields: Vec<Field>,
}

impl Reply {
    pub fn text(&self, i: usize) -> String {
        self.fields[i].value.to_string()
    }

    pub fn checked(&self, i: usize) -> bool {
        self.fields[i].checked
    }

    pub fn index(&self, i: usize) -> usize {
        self.fields[i].index.max(0) as usize
    }
}

fn strings(list: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(list.iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn card(s: &Side) -> DialogSide {
    DialogSide { title: s.title.as_str().into(), path: whole_path(&s.path).into(), detail: s.lines.join("\n").into() }
}

/// A long path must not be broken behind the letter of its drive or the arrow.
fn whole_path(text: &str) -> String {
    text.replace(":\\", ":\u{2060}\\").replace("→ ", "→\u{a0}")
}

/// The last button is always the one that Escape presses.
impl Dialog {
    pub fn new(title: impl Into<String>) -> Dialog {
        Dialog {
            title: title.into(),
            message: String::new(),
            report: String::new(),
            sides: Vec::new(),
            buttons: Vec::new(),
            danger: false,
            width: 460.0,
            fields: Vec::new(),
            done: None,
            follow: None,
        }
    }

    pub fn message(mut self, text: impl Into<String>) -> Self {
        self.message = text.into();
        self
    }

    pub fn report(mut self, text: impl Into<String>) -> Self {
        self.report = text.into();
        self.width = 640.0;
        self
    }

    pub fn width(mut self, w: f32) -> Self {
        self.width = w;
        self
    }

    fn field(mut self, f: Field) -> Self {
        self.fields.push(f);
        self
    }

    pub fn text(self, label: &str, value: impl Into<SharedString>) -> Self {
        self.field(Field {
            kind: FieldKind::Text,
            label: label.into(),
            value: value.into(),
            ..Default::default()
        })
    }

    pub fn password(self, label: &str) -> Self {
        self.field(Field { kind: FieldKind::Password, label: label.into(), ..Default::default() })
    }

    pub fn check(self, label: &str, checked: bool) -> Self {
        self.field(Field { kind: FieldKind::Check, label: label.into(), checked, ..Default::default() })
    }

    pub fn combo(self, label: &str, options: &[String], index: usize) -> Self {
        self.field(Field {
            kind: FieldKind::Combo,
            label: label.into(),
            options: strings(options),
            index: index as i32,
            ..Default::default()
        })
    }

    /// Several lines.
    pub fn area(self, label: &str) -> Self {
        self.field(Field { kind: FieldKind::Area, label: label.into(), ..Default::default() })
    }

    /// The last field appears only when `follow` wants it.
    pub fn hidden(mut self, on: bool) -> Self {
        if let Some(f) = self.fields.last_mut() {
            f.hidden = on;
        }
        self
    }

    /// A line that only tells something; `follow` may change it.
    pub fn note(self, text: impl Into<SharedString>) -> Self {
        self.field(Field { kind: FieldKind::Note, label: text.into(), ..Default::default() })
    }

    pub fn follow(mut self, f: impl Fn(&mut [Field]) + 'static) -> Self {
        self.follow = Some(Rc::new(f));
        self
    }

    pub fn buttons(mut self, names: &[&str]) -> Self {
        self.buttons = names.iter().map(|n| tr(n)).collect();
        self
    }

    pub fn danger(mut self, on: bool) -> Self {
        self.danger = on;
        self
    }

    pub fn show(mut self, app: &Rc<App>, done: impl FnOnce(&Rc<App>, Reply) + 'static) {
        self.done = Some(Box::new(done));
        app.dialogs.borrow_mut().push_back(self);
        app.show_next_dialog();
    }

    /// `done` runs only for the first button.
    pub fn accept(self, app: &Rc<App>, done: impl FnOnce(&Rc<App>, Reply) + 'static) {
        self.show(app, |app, r| {
            if r.button == 0 {
                done(app, r)
            }
        })
    }
}

impl App {
    pub fn info(self: &Rc<Self>, title: &str, text: impl Into<String>) {
        Dialog::new(title).message(text).buttons(&["OK"]).show(self, |_, _| {});
    }

    pub fn error(self: &Rc<Self>, text: impl Into<String>) {
        self.info(&tr("Error"), text);
    }

    pub fn io_error(self: &Rc<Self>, path: &Path, e: &std::io::Error) {
        self.error(format!("{}\n{}", commander_core::fs::show(path), commander_core::ops::describe_fully(path, e)));
    }

    /// Dialogs are shown one after another.
    pub fn show_next_dialog(self: &Rc<Self>) {
        if self.dialog.borrow().is_some() {
            return;
        }
        let Some(mut d) = self.dialogs.borrow_mut().pop_front() else { return };
        self.close_menu();
        self.generation.set(self.generation.get() + 1);
        if let Some(follow) = d.follow.clone() {
            follow(&mut d.fields);
        }
        self.win.set_dialog_fields(ModelRc::new(VecModel::from(d.fields.clone())));
        let message = whole_path(&d.message);
        self.win.set_dialog(DialogState {
            open: true,
            title: d.title.as_str().into(),
            message: message.into(),
            report: d.report.as_str().into(),
            sides: ModelRc::new(VecModel::from(d.sides.iter().map(card).collect::<Vec<_>>())),
            buttons: strings(&d.buttons),
            danger: d.danger,
            width: d.width,
            generation: self.generation.get(),
        });
        *self.dialog.borrow_mut() = Some(d);
    }

    /// Something that took a while is known now. Nothing happens if another dialog is
    /// there meanwhile.
    pub fn dialog_note(&self, generation: i32, i: usize, text: String) {
        if self.generation.get() == generation && self.win.get_dialog().open {
            self.dialog_changed(i as i32, |f| f.label = text.into());
        }
    }

    fn dialog_changed(&self, i: i32, change: impl FnOnce(&mut Field)) {
        let fields = {
            let mut dialog = self.dialog.borrow_mut();
            let Some(d) = dialog.as_mut() else { return };
            change(&mut d.fields[i as usize]);
            // Without it nothing has to be shown again.
            let Some(follow) = d.follow.clone() else { return };
            follow(&mut d.fields);
            d.fields.clone()
        };
        let shown = self.win.get_dialog_fields();
        for (n, f) in fields.into_iter().enumerate() {
            if shown.row_data(n).is_some_and(|old| old != f) {
                shown.set_row_data(n, f);
            }
        }
    }

    pub fn connect_dialogs(self: &Rc<Self>) {
        let win = &self.win;
        let app = Rc::downgrade(self);
        win.on_dialog_edited(move |i, text| {
            app.upgrade().unwrap().dialog_changed(i, |f| f.value = text);
        });
        let app = Rc::downgrade(self);
        win.on_dialog_toggled(move |i, on| {
            app.upgrade().unwrap().dialog_changed(i, |f| f.checked = on);
        });
        let app = Rc::downgrade(self);
        win.on_dialog_chosen(move |i, n| {
            app.upgrade().unwrap().dialog_changed(i, |f| f.index = n);
        });
        let app = Rc::downgrade(self);
        win.on_dialog_pressed(move |i| {
            // The elements of the dialog are still busy with this event.
            crate::app::later(&app.upgrade().unwrap(), move |app| {
                let Some(d) = app.dialog.borrow_mut().take() else { return };
                let mut state = app.win.get_dialog();
                state.open = false;
                app.win.set_dialog(state);
                app.win.invoke_focus_list();
                if let Some(done) = d.done {
                    done(app, Reply { button: i.max(0) as usize, fields: d.fields });
                }
                app.show_next_dialog();
            });
        });

        let app = Rc::downgrade(self);
        win.on_flyout_closed(move || crate::app::later(&app.upgrade().unwrap(), |a| a.close_menu()));
        let app = Rc::downgrade(self);
        win.on_flyout_picked(move |i| {
            crate::app::later(&app.upgrade().unwrap(), move |app| {
                let action = {
                    let menu = app.menu.borrow();
                    menu.items.get(i as usize).filter(|m| m.enabled).map(|m| m.action.clone())
                };
                app.close_menu();
                if let Some(action) = action.flatten() {
                    action(app);
                }
            });
        });
        let app = Rc::downgrade(self);
        win.on_flyout_quick_picked(move |i| {
            crate::app::later(&app.upgrade().unwrap(), move |app| {
                let quick = app.menu.borrow().quick.get(i as usize).cloned();
                match quick {
                    // The menu stays, another command may do.
                    Some((_, title, Some(why))) => app.toast(format!("{title}: {why}")),
                    Some((name, ..)) => {
                        app.close_menu();
                        app.command(&name);
                    }
                    None => {}
                }
            });
        });
        let app = Rc::downgrade(self);
        win.on_flyout_removed(move |i| {
            crate::app::later(&app.upgrade().unwrap(), move |app| {
                let remove = app.menu.borrow().on_remove.clone();
                if let Some(remove) = remove {
                    remove(app, i as usize);
                }
            });
        });
        let app = Rc::downgrade(self);
        win.on_flyout_typed(move |text| {
            let app = app.upgrade().unwrap();
            let Some(c) = text.chars().next().filter(|c| c.is_alphanumeric()) else { return };
            let current = app.win.get_flyout_current();
            let (next, only) = {
                let menu = app.menu.borrow();
                let mut hits: Vec<i32> = (0i32..)
                    .zip(&menu.items)
                    .filter(|(_, m)| m.enabled && m.action.is_some() && starts_with(&m.title, c))
                    .map(|(i, _)| i)
                    .collect();
                let drive = |i: &i32| menu.letters && has_letter(&menu.items[*i as usize].title);
                if hits.iter().any(drive) {
                    hits.retain(drive);
                }
                let next = hits.iter().find(|i| **i > current).or(hits.first()).copied();
                (next, menu.letters && hits.len() == 1)
            };
            let Some(next) = next else { return };
            app.win.set_flyout_current(next);
            if only {
                app.win.invoke_flyout_picked(next);
            }
        });
        let app = Rc::downgrade(self);
        win.on_flyout_sideways(move |step| {
            let app = app.upgrade().unwrap();
            let open = app.win.get_open_menu();
            let n = app.win.get_menus().row_count() as i32;
            if open >= 0 {
                app.win.invoke_open_menu_at((open + step).rem_euclid(n));
            }
        });
    }
}

type Action = Rc<dyn Fn(&Rc<App>)>;

pub struct MenuItem {
    pub title: String,
    pub detail: String,
    pub enabled: bool,
    pub checked: bool,
    /// The icon of a drive, see `DriveIcons` in Slint.
    pub sign: &'static str,
    /// `None` is a separator, or a heading if there is a title.
    pub action: Option<Action>,
}

impl MenuItem {
    pub fn new(title: impl Into<String>, action: impl Fn(&Rc<App>) + 'static) -> MenuItem {
        MenuItem {
            title: title.into(),
            detail: String::new(),
            enabled: true,
            checked: false,
            sign: "",
            action: Some(Rc::new(action)),
        }
    }

    pub fn detail(mut self, text: impl Into<String>) -> Self {
        self.detail = text.into();
        self
    }

    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }

    pub fn sign(mut self, sign: &'static str) -> Self {
        self.sign = sign;
        self
    }

    pub fn separator() -> MenuItem {
        MenuItem::heading("")
    }

    pub fn heading(title: &str) -> MenuItem {
        MenuItem {
            title: title.into(),
            detail: String::new(),
            enabled: false,
            checked: false,
            sign: "",
            action: None,
        }
    }
}

#[derive(Default)]
pub struct Menu {
    pub title: String,
    pub hint: String,
    pub items: Vec<MenuItem>,
    pub width: f32,
    /// Buttons at the top: the command, its name and why it cannot be used now.
    pub quick: Vec<(String, String, Option<String>)>,
    /// A letter opens its item at once instead of only moving to it.
    pub letters: bool,
    /// The Delete key on an item.
    pub on_remove: Option<Rc<dyn Fn(&Rc<App>, usize)>>,
}

impl App {
    pub fn show_menu(self: &Rc<Self>, menu: Menu, x: f32, y: f32, current: usize) {
        let items: Vec<MenuItemInfo> = menu
            .items
            .iter()
            .map(|m| MenuItemInfo {
                title: m.title.as_str().into(),
                detail: m.detail.as_str().into(),
                separator: m.action.is_none(),
                enabled: m.enabled,
                checked: m.checked,
                sign: m.sign.into(),
            })
            .collect();
        self.generation.set(self.generation.get() + 1);
        self.win.set_flyout_items(ModelRc::new(VecModel::from(items)));
        let quick = menu.quick.iter().map(|(name, title, obstacle)| QuickAction {
            name: name.as_str().into(),
            title: title.as_str().into(),
            enabled: obstacle.is_none(),
        });
        let lines = menu.quick.iter().filter(|q| q.0 == commander_core::config::LINE).count();
        self.win.set_flyout_quick_lines(lines as i32);
        self.win.set_flyout_quick(ModelRc::new(VecModel::from(quick.collect::<Vec<_>>())));
        self.win.set_flyout_current(current as i32);
        self.win.set_flyout(FlyoutState {
            open: true,
            x,
            y,
            width: menu.width.max(180.0),
            title: menu.title.as_str().into(),
            hint: menu.hint.as_str().into(),
            generation: self.generation.get(),
        });
        *self.menu.borrow_mut() = menu;
    }

    pub fn close_menu(self: &Rc<Self>) {
        if self.win.get_flyout().open {
            self.win.set_flyout(FlyoutState::default());
            self.win.set_open_menu(-1);
            self.win.invoke_focus_list();
        }
    }

    /// Where a menu that belongs to a panel appears.
    pub fn menu_place(&self, side: usize) -> (f32, f32) {
        let size = self.win.window().size().to_logical(self.win.window().scale_factor());
        let split = self.win.get_split();
        if self.win.get_stacked() {
            (60.0, if side == 0 { 190.0 } else { 190.0 + (size.height - 180.0) * split })
        } else {
            (if side == 0 { 40.0 } else { size.width * split + 40.0 }, 190.0)
        }
    }
}
