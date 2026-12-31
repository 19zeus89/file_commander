//! The month that drops down from a field with a date.

use chrono::{Datelike, NaiveDate};
use commander_core::{search, tr};
use commander_ui::Calendar;
use slint::{ComponentHandle, Global, ModelRc, SharedString, VecModel};
use std::cell::Cell;
use std::rc::Rc;

pub const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];

/// The year and the month that are shown, and the chosen day.
#[derive(Default)]
struct Shown {
    month: Cell<(i32, u32)>,
    day: Cell<Option<(i32, u32, u32)>>,
}

impl Shown {
    fn show(&self, c: &Calendar, year: i32, month: u32) {
        self.month.set((year, month));
        c.set_title(format!("{} {year}", tr(MONTHS[(month as usize - 1) % 12])).into());
        c.set_days(ModelRc::new(VecModel::from(days_of(year, month))));
        let here = |d: Option<(i32, u32, u32)>| d.filter(|d| (d.0, d.1) == (year, month)).map_or(0, |d| d.2 as i32);
        c.set_today(here(Some(ymd(today()))));
        c.set_chosen(here(self.day.get()));
    }
}

/// Every window has a calendar of its own.
pub fn connect<W>(win: &W)
where
    W: ComponentHandle + 'static,
    for<'a> Calendar<'a>: Global<'a, W>,
{
    let calendar = win.global::<Calendar>();
    let week = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].map(|d| SharedString::from(tr(d)));
    calendar.set_week(ModelRc::new(VecModel::from(week.to_vec())));
    let shown = Rc::new(Shown::default());

    let (s, w) = (shown.clone(), win.as_weak());
    calendar.on_open(move |text| {
        if let Some(w) = w.upgrade() {
            let date = search::parse_date(&text).ok().map(|d| ymd(d.0.date()));
            s.day.set(date);
            let (y, m, _) = date.unwrap_or_else(|| ymd(today()));
            s.show(&w.global::<Calendar>(), y, m);
        }
    });
    let (s, w) = (shown.clone(), win.as_weak());
    calendar.on_turn(move |by| {
        if let Some(w) = w.upgrade() {
            let (y, m) = s.month.get();
            let n = (y * 12 + m as i32 - 1 + by).clamp(12 * 1601, 12 * 9999);
            s.show(&w.global::<Calendar>(), n.div_euclid(12), n.rem_euclid(12) as u32 + 1);
        }
    });
    calendar.on_pick(move |day| {
        let (y, m) = shown.month.get();
        format!("{day:02}.{m:02}.{y}").into()
    });
}

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

fn ymd(d: NaiveDate) -> (i32, u32, u32) {
    (d.year(), d.month(), d.day())
}

/// The days of a month in rows of seven, zeros before the first one.
fn days_of(year: i32, month: u32) -> Vec<i32> {
    let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else { return Vec::new() };
    let count = first.iter_days().take_while(|d| d.month() == month).count() as i32;
    let empty = first.weekday().num_days_from_monday() as usize;
    std::iter::repeat_n(0, empty).chain(1..=count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months() {
        // The first of February 2024 was a Thursday.
        let days = days_of(2024, 2);
        assert_eq!((days.len(), &days[..5], days.last()), (3 + 29, &[0, 0, 0, 1, 2][..], Some(&29)));
        assert_eq!(days_of(2026, 6)[0], 1);
    }
}
