//! Colours of Midnight Commander.

use ratatui::style::{Color, Modifier, Style};

const BLUE: Color = Color::Blue;
const CYAN: Color = Color::Cyan;
const BLACK: Color = Color::Black;
const GREY: Color = Color::Gray;
const WHITE: Color = Color::White;
const YELLOW: Color = Color::LightYellow;

pub const PANEL: Style = Style::new().fg(GREY).bg(BLUE);
pub const FRAME: Style = Style::new().fg(GREY).bg(BLUE);
pub const HEADER: Style = Style::new().fg(YELLOW).bg(BLUE);
pub const DIR: Style = Style::new().fg(WHITE).bg(BLUE).add_modifier(Modifier::BOLD);
pub const EXE: Style = Style::new().fg(Color::LightGreen).bg(BLUE);
pub const LINK: Style = Style::new().fg(Color::LightCyan).bg(BLUE);
pub const ARCHIVE: Style = Style::new().fg(Color::LightMagenta).bg(BLUE);
pub const HIDDEN: Style = Style::new().fg(Color::DarkGray).bg(BLUE);
pub const BROKEN: Style = Style::new().fg(Color::LightRed).bg(BLUE);
pub const MARKED: Style = Style::new().fg(YELLOW).bg(BLUE).add_modifier(Modifier::BOLD);
pub const CURSOR: Style = Style::new().fg(BLACK).bg(CYAN);
pub const CURSOR_MARKED: Style = Style::new().fg(YELLOW).bg(CYAN).add_modifier(Modifier::BOLD);
pub const TITLE_ACTIVE: Style = Style::new().fg(BLACK).bg(CYAN);

pub const MENU: Style = Style::new().fg(BLACK).bg(CYAN);
pub const MENU_CURSOR: Style = Style::new().fg(WHITE).bg(BLACK).add_modifier(Modifier::BOLD);
pub const KEY: Style = Style::new().fg(WHITE).bg(BLACK);
pub const KEY_TEXT: Style = Style::new().fg(BLACK).bg(CYAN);
pub const COMMAND: Style = Style::new().fg(GREY).bg(BLACK);

pub const DIALOG: Style = Style::new().fg(BLACK).bg(GREY);
pub const DIALOG_TITLE: Style = Style::new().fg(BLUE).bg(GREY).add_modifier(Modifier::BOLD);
pub const ERROR: Style = Style::new().fg(WHITE).bg(Color::Red);
pub const ERROR_TITLE: Style = Style::new().fg(YELLOW).bg(Color::Red).add_modifier(Modifier::BOLD);
pub const INPUT: Style = Style::new().fg(BLACK).bg(CYAN);
pub const FOCUS: Style = Style::new().fg(BLACK).bg(CYAN).add_modifier(Modifier::BOLD);
pub const ERROR_FOCUS: Style = Style::new().fg(BLACK).bg(GREY).add_modifier(Modifier::BOLD);
pub const SHADOW: Style = Style::new().fg(Color::DarkGray).bg(BLACK);
pub const GAUGE: Style = Style::new().fg(WHITE).bg(BLUE);

pub const VIEW: Style = Style::new().fg(GREY).bg(BLUE);
pub const VIEW_BAR: Style = Style::new().fg(BLACK).bg(CYAN);
pub const FOUND: Style = Style::new().fg(BLACK).bg(Color::Yellow);
pub const SELECTION: Style = Style::new().fg(BLACK).bg(CYAN);
