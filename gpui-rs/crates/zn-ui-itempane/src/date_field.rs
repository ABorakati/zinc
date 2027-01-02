//! The date rows of the Info section: the day, the month and the year side by side, or one line of text for a date
//! that they cannot hold (`Spring 2026`, `in press`, `1995-96`).
//!
//! What a date means is decided by [`zn_base::date`], which also decides what is stored, sorted and synced. A date is
//! saved when its row is left or with Enter, and one that was not changed is never written again.

use std::cell::RefCell;

use gpui::{
    Anchor, AnyElement, Context, CursorStyle, Div, Entity, FocusHandle, Focusable, KeyDownEvent, MouseButton, Role,
    SharedString, Stateful, Subscription, Window, anchored, deferred, div, point, prelude::*, px,
};
use zn_base::date::{CalendarDate, calendar_date, complete_year, day_first_date, days_in_month, utc_year};
use zn_i18n::{Arg, MsgId};
use zn_ui_state::ToastKind;
use zn_ui_theme::bidi::{Dir, bidi_isolate, is_rtl};
use zn_ui_theme::text_input::Paste;
use zn_ui_theme::{
    DirExt, LogicalStyled, TextInputEvent, ThemeTokens, ZnTextInput, focus_ring_shadows, hot_call, icon, icon_button,
    tf, tr, with_alpha,
};

use crate::ItemPaneView;
use crate::schema_fields::{FieldEditor, InfoField};
use crate::sections::{info_field_icon, info_label_width, pane_pad_x, render_meta_row};

/// The month names that [`zn_base::date`] reads.
const ENGLISH_MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];
const MONTH_NAMES: [MsgId; 12] = [
    MsgId::MonthJanuary,
    MsgId::MonthFebruary,
    MsgId::MonthMarch,
    MsgId::MonthApril,
    MsgId::MonthMay,
    MsgId::MonthJune,
    MsgId::MonthJuly,
    MsgId::MonthAugust,
    MsgId::MonthSeptember,
    MsgId::MonthOctober,
    MsgId::MonthNovember,
    MsgId::MonthDecember,
];

const DAY_W: f32 = 42.;
const YEAR_W: f32 = 52.;
/// Room for the longest name, "September", and the arrows next to it.
const MONTH_MIN_W: f32 = 92.;
const PART_GAP: f32 = 4.;
const BUTTON_W: f32 = 24.;
const BUTTON_GAP: f32 = 2.;

fn month_name(month: u32) -> SharedString {
    tr(MONTH_NAMES[month as usize - 1])
}

fn this_year() -> i32 {
    utc_year(
        web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64),
    )
}

/// The year, month and day that Zinc finds in `raw`.
pub(crate) fn read_date(raw: &str) -> Option<CalendarDate> {
    calendar_date(raw, this_year())
}

// ---------------------------------------------------------------------------
// What a date says
// ---------------------------------------------------------------------------

/// How a stored date is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShownDate {
    /// In the three fields; `None` is an empty date.
    Fields(Option<CalendarDate>),
    /// As text, because the three fields would leave a part of it out.
    Text,
}

/// How `raw` is shown, in the year `current_year`.
pub fn shown_date(raw: &str, current_year: i32) -> ShownDate {
    let raw = raw.trim();
    if raw.is_empty() {
        return ShownDate::Fields(None);
    }
    match calendar_date(raw, current_year) {
        Some(date) if says_no_more_than(raw, date) => ShownDate::Fields(Some(date)),
        _ => ShownDate::Text,
    }
}

/// Whether every word and number in `raw` is the day, the month or the year of `date`.
fn says_no_more_than(raw: &str, date: CalendarDate) -> bool {
    // `2024-05-17T10:30:00Z`: the time of day is not a part of the date.
    let time = raw.as_bytes().get(10).is_some_and(|b| matches!(b, b'T' | b' '))
        && raw.get(11..).is_some_and(|t| t.contains(':') && !t.contains(|c: char| c.is_alphabetic() && c != 'Z'));
    let raw = if time && raw.is_char_boundary(10) { &raw[..10] } else { raw };
    if raw.contains(|c: char| !(c.is_alphanumeric() || c.is_whitespace() || matches!(c, '-' | '/' | '.' | ','))) {
        return false;
    }
    let (mut year, mut month, mut day) = (Some(date.year as u32), date.month, date.day);
    raw.split(|c: char| !c.is_alphanumeric() || matches!(c, '年' | '月' | '日'))
        .filter(|word| !word.is_empty())
        .all(|word| {
            let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
            if digits.is_empty() {
                let named = month.is_some_and(|m| is_month_word(word, m));
                return named && month.take().is_some();
            }
            let ordinal = matches!(&word[digits.len()..], "st" | "nd" | "rd" | "th");
            if digits.len() != word.len() && !ordinal {
                return false;
            }
            let Ok(number) = digits.parse::<u32>() else { return false };
            let is_year = |y: u32| y == number || (digits.len() <= 2 && y % 100 == number);
            if day == Some(number) {
                day = None;
            } else if month == Some(number) && !ordinal {
                month = None;
            } else if year.is_some_and(is_year) && !ordinal {
                year = None;
            } else {
                return false;
            }
            true
        })
}

/// `May`, `sept`, `December`: at least three letters of the English name.
fn is_month_word(word: &str, month: u32) -> bool {
    let word = word.to_ascii_lowercase();
    word.len() >= 3 && ENGLISH_MONTHS[month as usize - 1].to_ascii_lowercase().starts_with(&word)
}

/// The month that `typed` names: a number, or the first letters of its name in the language of the app or in English.
fn typed_month(typed: &str) -> Option<u32> {
    if let Ok(number) = typed.parse::<u32>() {
        return (1..=12).contains(&number).then_some(number);
    }
    let typed = typed.to_lowercase();
    (1..=12u32).find(|m| month_starts_with(*m, &typed))
}

fn month_starts_with(month: u32, typed: &str) -> bool {
    let i = month as usize - 1;
    !typed.is_empty()
        && (zn_i18n::t(MONTH_NAMES[i]).as_str().to_lowercase().starts_with(typed)
            || ENGLISH_MONTHS[i].to_ascii_lowercase().starts_with(typed))
}

/// Add `letter` to what was typed for the month so far. Letters that lead nowhere start again, and the same letter
/// again takes the next month that starts with it.
fn type_month(typed: &mut String, letter: &str, current: Option<u32>) -> Option<u32> {
    let letter = letter.to_lowercase();
    let same_again = !typed.is_empty() && typed.replace(&letter, "").is_empty();
    typed.push_str(&letter);
    if let Some(month) = typed_month(typed) {
        return Some(month);
    }
    if same_again && let Some(current) = current {
        let next = (1..=12).map(|step| (current - 1 + step) % 12 + 1).find(|m| month_starts_with(*m, &letter));
        if next.is_some() {
            return next;
        }
    }
    *typed = letter;
    // A zero can still become `05`.
    typed_month(typed).or(current)
}

/// Why a date cannot be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DateProblem {
    DayWithoutMonth,
    NoYear,
    YearDigits,
    /// The day, the month and, when it matters, the year.
    NoSuchDay(u32, u32, Option<i32>),
}

impl DateProblem {
    fn message(self) -> SharedString {
        match self {
            Self::DayWithoutMonth => tr(MsgId::ItemPaneDateDayNeedsMonth),
            Self::NoYear => tr(MsgId::ItemPaneDateNeedsYear),
            Self::YearDigits => tr(MsgId::ItemPaneDateYearDigits),
            Self::NoSuchDay(day, month, year) => {
                let date = match year {
                    Some(year) => full_date(CalendarDate { year, month: Some(month), day: Some(day) }),
                    None => tf(
                        MsgId::ItemPaneDateDayMonth,
                        &[("day", Arg::Int(i64::from(day))), ("month", Arg::Text(&month_name(month)))],
                    ),
                };
                tf(MsgId::ItemPaneDateNoSuchDay, &[("date", Arg::Text(&date))])
            }
        }
    }
}

/// `4 March 2024`, for a date with a month and a day.
fn full_date(date: CalendarDate) -> SharedString {
    let (Some(month), Some(day)) = (date.month, date.day) else {
        return date.year.to_string().into();
    };
    tf(
        MsgId::ItemPaneDateInWords,
        &[
            ("day", Arg::Ltr(&day.to_string())),
            ("month", Arg::Text(&month_name(month))),
            ("year", Arg::Ltr(&date.year.to_string())),
        ],
    )
}

/// The year that was typed: `1994`, or `94` with the century completed.
fn typed_year(year: &str, current_year: i32) -> Result<i32, DateProblem> {
    match (year.len(), year.parse::<i32>()) {
        (0, _) => Err(DateProblem::NoYear),
        (2, Ok(y)) => Ok(complete_year(y, current_year)),
        (4, Ok(y)) if y > 0 => Ok(y),
        _ => Err(DateProblem::YearDigits),
    }
}

/// What the three fields are saved as: `1994`, `1994-05`, `1994-05-17`, or nothing.
fn iso_date(day: &str, month: Option<u32>, year: &str, current_year: i32) -> Result<String, DateProblem> {
    if day.is_empty() && month.is_none() && year.is_empty() {
        return Ok(String::new());
    }
    if !day.is_empty() && month.is_none() {
        return Err(DateProblem::DayWithoutMonth);
    }
    let year = typed_year(year, current_year)?;
    let Some(month) = month else { return Ok(format!("{year:04}")) };
    if day.is_empty() {
        return Ok(format!("{year:04}-{month:02}"));
    }
    let day = day.parse().unwrap_or(0);
    if !(1..=days_in_month(year, month)).contains(&day) {
        return Err(DateProblem::NoSuchDay(day, month, Some(year)));
    }
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

/// A day that the month does not have, said while it is typed. A year that is still being typed is not looked at.
fn impossible_day(day: &str, month: Option<u32>, year: &str) -> Option<DateProblem> {
    let (day, month) = (day.parse::<u32>().ok()?, month?);
    let year = year.parse::<i32>().ok().filter(|y| year.len() == 4 && *y > 0);
    // 2000 was a leap year.
    (day > days_in_month(year.unwrap_or(2000), month)).then_some(DateProblem::NoSuchDay(day, month, year))
}

/// The digits of `text`, as 0 to 9 whatever the keyboard writes, at most `max` of them.
fn digits_of(text: &str, max: usize) -> String {
    text.chars()
        .filter_map(|c| match c {
            '0'..='9' => Some(c),
            '٠'..='٩' => char::from_digit(c as u32 - '٠' as u32, 10),
            '۰'..='۹' => char::from_digit(c as u32 - '۰' as u32, 10),
            _ => None,
        })
        .take(max)
        .collect()
}

// ---------------------------------------------------------------------------
// The row that is being edited
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatePart {
    Day,
    Month,
    Year,
}

impl DatePart {
    fn id(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    fn name(self) -> SharedString {
        tr(match self {
            Self::Day => MsgId::ItemPaneDateDay,
            Self::Month => MsgId::ItemPaneDateMonth,
            Self::Year => MsgId::ItemPaneDateYear,
        })
    }
}

/// Day, month and year as they are in the fields.
type Parts = (String, Option<u32>, String);

fn parts_of(date: Option<CalendarDate>) -> Parts {
    date.map_or_else(Parts::default, |d| {
        (d.day.map(|d| d.to_string()).unwrap_or_default(), d.month, format!("{:04}", d.year))
    })
}

struct DateEdit {
    /// One line of text in `field_input` instead of the three fields.
    as_text: bool,
    /// The field with the keyboard, or the one that had it last.
    part: DatePart,
    /// The keyboard is on the button or on one of the readings.
    beside_parts: bool,
    month: Option<u32>,
    month_typed: String,
    /// The open list of months, and its line that Enter takes: 0 is "No month".
    menu: Option<usize>,
    /// What the fields were filled with, and the text that stays when nobody changes them.
    filled: Parts,
    text: String,
    /// The fields hold only what Zinc understands of `text`.
    from_text: bool,
    /// Said after a try to save, until something changes.
    problem: Option<DateProblem>,
    /// The two ways to read the numbers of the date, the one Zinc uses first.
    readings: Option<[CalendarDate; 2]>,
    _focus: Vec<Subscription>,
}

/// The fields of the one date row that can be edited at a time, and what the others show.
pub(crate) struct DateRows {
    day: Entity<ZnTextInput>,
    year: Entity<ZnTextInput>,
    month_focus: FocusHandle,
    /// The three fields, and the whole row with its button and its note.
    parts_focus: FocusHandle,
    row_focus: FocusHandle,
    edit: Option<DateEdit>,
    /// The dates that were drawn last, so that scrolling does not read them again.
    shown: RefCell<Vec<(String, ShownDate)>>,
    _inputs: [Subscription; 2],
}

impl DateRows {
    pub(crate) fn new(cx: &mut Context<ItemPaneView>) -> Self {
        let input = |cx: &mut Context<ItemPaneView>| cx.new(|cx| ZnTextInput::new("", cx).with_transparent_bg());
        let (day, year) = (input(cx), input(cx));
        let events = |part: DatePart, input: &Entity<ZnTextInput>, cx: &mut Context<ItemPaneView>| {
            cx.subscribe(input, move |this, _, event: &TextInputEvent, cx| {
                hot_call(|| this.on_date_input_event(part, event, cx))
            })
        };
        let inputs = [events(DatePart::Day, &day, cx), events(DatePart::Year, &year, cx)];
        Self {
            day,
            year,
            month_focus: cx.focus_handle().tab_stop(true),
            parts_focus: cx.focus_handle(),
            row_focus: cx.focus_handle(),
            edit: None,
            shown: RefCell::default(),
            _inputs: inputs,
        }
    }

    fn shown(&self, raw: &str) -> ShownDate {
        let mut shown = self.shown.borrow_mut();
        if let Some((_, date)) = shown.iter().find(|(text, _)| text == raw) {
            return *date;
        }
        // A patent has the most dates: four.
        if shown.len() >= 8 {
            shown.clear();
        }
        let date = shown_date(raw, this_year());
        shown.push((raw.to_owned(), date));
        date
    }

    /// The edit ends here, or the field that is edited now is not a date.
    pub(crate) fn stop_edit(&mut self) {
        self.edit = None;
    }
}

fn readings_of(text: &str) -> Option<[CalendarDate; 2]> {
    let year = this_year();
    let other = day_first_date(text, year)?;
    Some([calendar_date(text, year)?, other])
}

impl ItemPaneView {
    fn date_parts(&self, edit: &DateEdit, cx: &Context<Self>) -> Parts {
        (self.dates.day.read(cx).text().to_owned(), edit.month, self.dates.year.read(cx).text().to_owned())
    }

    /// What the open date row would save. `None` when no date is being edited.
    fn date_value(&self, with_enter: bool, cx: &Context<Self>) -> Option<Result<String, DateProblem>> {
        let edit = self.dates.edit.as_ref()?;
        if edit.as_text {
            let text = self.field_input.read(cx).text();
            return Some(Ok(if text.trim().is_empty() { String::new() } else { text.to_owned() }));
        }
        let parts = self.date_parts(edit, cx);
        let confirmed = with_enter && edit.from_text && parts != Parts::default();
        if parts == edit.filled && !confirmed {
            return Some(Ok(edit.text.clone()));
        }
        Some(iso_date(&parts.0, parts.1, &parts.2, this_year()))
    }

    /// Ends the edit of a date that gives way to something else and returns what to save. A date that cannot be saved
    /// keeps its old value, and a message says why. `None` when no date is being edited.
    pub(crate) fn take_date_edit(&mut self, cx: &mut Context<Self>) -> Option<Option<String>> {
        let value = self.date_value(false, cx)?;
        self.dates.stop_edit();
        Some(match value {
            Ok(value) => Some(value),
            Err(problem) => {
                self.state.update(cx, |s, cx| {
                    s.toast(tr(MsgId::ItemPaneDateNotSaved), Some(problem.message().to_string()), ToastKind::Error, cx);
                });
                None
            }
        })
    }

    /// Save the open date row and close it. With a date that cannot be saved it stays open and says why. Returns
    /// whether a date was being edited.
    pub(crate) fn commit_date_edit(&mut self, with_enter: bool, cx: &mut Context<Self>) -> bool {
        match self.date_value(with_enter, cx) {
            None => return false,
            Some(Ok(value)) => self.finish_date_edit(value, cx),
            Some(Err(problem)) => {
                self.complete_typed_year(cx);
                if let Some(edit) = self.dates.edit.as_mut() {
                    edit.problem = Some(problem);
                }
                cx.notify();
            }
        }
        true
    }

    fn finish_date_edit(&mut self, value: String, cx: &mut Context<Self>) {
        self.dates.stop_edit();
        let active = self.active_edit.take();
        self.state.update(cx, |s, cx| {
            s.editing_field = None;
            cx.notify();
        });
        if let Some((key, field, stored)) = active
            && value != stored
        {
            self.apply_field_or_creator_patch(&key, &field, value, cx);
        }
    }

    /// Edit a date in its three fields, with the keyboard in `part`.
    pub(crate) fn begin_date_edit(
        &mut self,
        field: &str,
        stored: &str,
        part: DatePart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(previous) = self.active_edit.take() {
            self.save_edit(previous, cx);
        }
        if self.only_section.is_none() {
            self.compact_top_pane(cx);
        }
        self.field_suggest_index = None;
        self.creator_suggest_index = None;
        let item_key = self.last_item_key.clone().or_else(|| self.state.read(cx).primary_selected.clone());
        self.active_edit = item_key.map(|key| (key, field.to_owned(), stored.to_owned()));
        self.show_date_fields(stored.to_owned(), part, window, cx);
        let field = field.to_owned();
        self.state.update(cx, |s, cx| {
            s.editing_field = Some(field);
            cx.notify();
        });
    }

    /// Fill the three fields with what Zinc understands of `text`.
    fn show_date_fields(&mut self, text: String, part: DatePart, window: &mut Window, cx: &mut Context<Self>) {
        let year = this_year();
        let filled = parts_of(calendar_date(&text, year));
        self.fill_date_inputs(&filled, cx);
        self.open_date_edit(
            DateEdit {
                as_text: false,
                part,
                beside_parts: false,
                month: filled.1,
                month_typed: String::new(),
                menu: None,
                filled,
                from_text: shown_date(&text, year) == ShownDate::Text,
                problem: None,
                readings: readings_of(&text),
                text,
                _focus: Vec::new(),
            },
            window,
            cx,
        );
        self.focus_date_part(part, window, cx);
    }

    fn fill_date_inputs(&self, (day, _, year): &Parts, cx: &mut Context<Self>) {
        for (input, text, part) in [(&self.dates.day, day, DatePart::Day), (&self.dates.year, year, DatePart::Year)] {
            input.update(cx, |input, cx| {
                input.set_placeholder(part.name(), cx);
                input.set_text(text.clone(), cx);
            });
        }
    }

    /// `begin_field_edit` put the date into the box for one line of text.
    pub(crate) fn date_text_opened(&mut self, field: &str, window: &mut Window, cx: &mut Context<Self>) {
        if FieldEditor::of(field) != FieldEditor::Date {
            self.dates.stop_edit();
            return;
        }
        let text = self.field_input.read(cx).text().to_owned();
        let edit = DateEdit {
            as_text: true,
            part: DatePart::Year,
            beside_parts: false,
            month: None,
            month_typed: String::new(),
            menu: None,
            filled: Parts::default(),
            from_text: false,
            problem: None,
            readings: readings_of(&text),
            text,
            _focus: Vec::new(),
        };
        self.open_date_edit(edit, window, cx);
    }

    /// The text of a date changed. Returns whether a date is being edited as text.
    pub(crate) fn date_text_changed(&mut self, cx: &Context<Self>) -> bool {
        let Some(edit) = self.dates.edit.as_mut().filter(|edit| edit.as_text) else { return false };
        edit.readings = readings_of(self.field_input.read(cx).text());
        true
    }

    fn open_date_edit(&mut self, mut edit: DateEdit, window: &mut Window, cx: &mut Context<Self>) {
        let parts = [
            (DatePart::Day, self.dates.day.read(cx).focus_handle(cx)),
            (DatePart::Month, self.dates.month_focus.clone()),
            (DatePart::Year, self.dates.year.read(cx).focus_handle(cx)),
        ];
        // These reports come while the window is drawn. What they change is drawn only if it is changed after that, and
        // the keyboard can have moved on by then.
        edit._focus = parts
            .into_iter()
            .map(|(part, focus)| {
                let focused = focus.clone();
                cx.on_focus(&focus, window, move |_, window, cx| {
                    let focused = focused.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        if focused.is_focused(window) {
                            this.date_part_focused(part, cx);
                        }
                    });
                })
            })
            .collect();
        edit._focus.push(cx.on_focus_out(&self.dates.row_focus.clone(), window, |_, _, window, cx| {
            cx.defer_in(window, |this, window, cx| {
                // In another window, perhaps to copy the date, the edit goes on.
                if window.is_window_active() && !this.dates.row_focus.contains_focused(window, cx) {
                    this.commit_date_edit(false, cx);
                }
            });
        }));
        edit._focus.push(cx.on_focus_out(&self.dates.parts_focus.clone(), window, |_, _, window, cx| {
            cx.defer_in(window, |this, window, cx| {
                let beside = this.dates.row_focus.contains_focused(window, cx)
                    && !this.dates.parts_focus.contains_focused(window, cx);
                if let Some(edit) = this.dates.edit.as_mut().filter(|edit| beside && !edit.as_text) {
                    edit.beside_parts = true;
                    this.complete_typed_year(cx);
                    cx.notify();
                }
            });
        }));
        self.dates.edit = Some(edit);
    }

    fn date_part_focused(&mut self, part: DatePart, cx: &mut Context<Self>) {
        let Some(edit) = self.dates.edit.as_mut() else { return };
        let was_beside = std::mem::take(&mut edit.beside_parts);
        if edit.part == part {
            if was_beside {
                cx.notify();
            }
            return;
        }
        let left = std::mem::replace(&mut edit.part, part);
        edit.month_typed.clear();
        edit.menu = None;
        let left = match left {
            DatePart::Day => Some(&self.dates.day),
            DatePart::Month => None,
            DatePart::Year => Some(&self.dates.year),
        };
        if let Some(input) = left {
            // The same text again: it is no longer selected.
            input.update(cx, |input, cx| input.replace_text(input.text().to_owned(), cx));
        }
        self.complete_typed_year(cx);
        cx.notify();
    }

    fn complete_typed_year(&mut self, cx: &mut Context<Self>) {
        let typed = self.dates.year.read(cx).text();
        if typed.len() == 2 && let Ok(year) = typed_year(typed, this_year()) {
            self.dates.year.update(cx, |input, cx| input.replace_text(year.to_string(), cx));
        }
    }

    /// Put the keyboard into one of the fields, with its text selected: typing replaces it.
    fn focus_date_part(&mut self, part: DatePart, window: &mut Window, cx: &mut Context<Self>) {
        self.date_part_focused(part, cx);
        let input = match part {
            DatePart::Day => &self.dates.day,
            DatePart::Year => &self.dates.year,
            DatePart::Month => {
                let focus = self.dates.month_focus.clone();
                window.focus(&focus, cx);
                return;
            }
        };
        let focus = input.update(cx, |input, cx| {
            input.select_all_text(cx);
            input.focus_handle(cx)
        });
        window.focus(&focus, cx);
    }

    fn on_date_input_event(&mut self, part: DatePart, event: &TextInputEvent, cx: &mut Context<Self>) {
        match event {
            TextInputEvent::Submit(_) => {
                self.commit_date_edit(true, cx);
            }
            TextInputEvent::Cancel => self.cancel_field_edit(cx),
            TextInputEvent::Changed(text) => {
                let (input, max) = match part {
                    DatePart::Day => (&self.dates.day, 2),
                    _ => (&self.dates.year, 4),
                };
                let digits = digits_of(text, max);
                if digits != *text {
                    input.update(cx, |input, cx| input.set_text(digits, cx));
                }
                self.date_changed(cx);
            }
        }
    }

    fn date_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = self.dates.edit.as_mut() {
            edit.problem = None;
            edit.readings = None;
        }
        cx.notify();
    }

    fn set_date_month(&mut self, month: Option<u32>, cx: &mut Context<Self>) {
        if let Some(edit) = self.dates.edit.as_mut()
            && edit.month != month
        {
            edit.month = month;
            self.date_changed(cx);
        }
    }

    /// Write the date as text. What was changed in the fields goes along.
    fn date_as_text(&mut self, field: &str, stored: &str, window: &mut Window, cx: &mut Context<Self>) {
        let same_row = self.active_edit.as_ref().is_some_and(|(_, edited, _)| edited == field);
        let typed = self.dates.edit.as_ref().filter(|edit| same_row && !edit.as_text).map(|edit| {
            let (day, month, year) = self.date_parts(edit, cx);
            match self.date_value(false, cx) {
                Some(Ok(value)) => value,
                // The day that does not exist, in words: the person is about to correct it.
                _ => [day.as_str(), month.map_or("", |m| ENGLISH_MONTHS[m as usize - 1]), year.as_str()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" "),
            }
        });
        if typed.is_some() {
            // The same date goes on, so there is nothing to save yet.
            self.active_edit = None;
            self.dates.stop_edit();
        }
        self.begin_field_edit(field, stored.to_owned(), 13.0, window, cx);
        if let Some(typed) = typed.filter(|typed| typed != stored) {
            self.field_input.update(cx, |input, cx| input.replace_text(typed, cx));
            self.date_text_changed(cx);
        }
    }

    /// Go back from text to the three fields.
    fn date_as_fields(&mut self, field: &str, stored: &str, window: &mut Window, cx: &mut Context<Self>) {
        let same_row = self.active_edit.as_ref().is_some_and(|(_, edited, _)| edited == field);
        if same_row && self.dates.edit.as_ref().is_some_and(|edit| edit.as_text) {
            let text = self.field_input.read(cx).text().to_owned();
            self.show_date_fields(text, DatePart::Year, window, cx);
            cx.notify();
        } else {
            self.begin_date_edit(field, stored, DatePart::Year, window, cx);
        }
    }

    /// A date pasted into one of the fields fills all three. Returns whether `text` was taken.
    fn paste_date(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = text.trim();
        if self.dates.edit.as_ref().is_none_or(|edit| edit.as_text) || text.is_empty() {
            return false;
        }
        let part = self.dates.edit.as_ref().map_or(DatePart::Year, |edit| edit.part);
        if text.chars().count() <= 4 && digits_of(text, 4).chars().count() == text.chars().count() {
            if part == DatePart::Month {
                self.set_date_month(typed_month(&digits_of(text, 4)), cx);
            }
            return part == DatePart::Month;
        }
        match shown_date(text, this_year()) {
            ShownDate::Fields(date) => {
                let parts = parts_of(date);
                self.fill_date_inputs(&parts, cx);
                self.set_date_month(parts.1, cx);
                self.date_changed(cx);
                if let Some(edit) = self.dates.edit.as_mut() {
                    edit.readings = readings_of(text);
                }
                self.focus_date_part(part, window, cx);
            }
            ShownDate::Text => {
                let Some((_, field, stored)) = self.active_edit.clone() else { return false };
                self.date_as_text(&field, &stored, window, cx);
                let text = text.replace(['\r', '\n'], " ");
                self.field_input.update(cx, |input, cx| input.replace_text(text, cx));
                self.date_text_changed(cx);
            }
        }
        true
    }

    /// The keys that belong to all three fields. The text fields and the month take the others.
    fn on_date_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.dates.edit.as_ref().filter(|edit| !edit.as_text) else { return };
        let mods = ev.keystroke.modifiers;
        if mods.control || mods.platform || mods.alt {
            return;
        }
        let part = edit.part;
        let next = match (ev.keystroke.key.as_str(), part) {
            ("tab", DatePart::Day) if !mods.shift => Some(DatePart::Month),
            ("tab", DatePart::Month) => Some(if mods.shift { DatePart::Day } else { DatePart::Year }),
            ("tab", DatePart::Year) if mods.shift => Some(DatePart::Month),
            // `17/5/1994` typed from the first field on.
            ("space" | "/" | "-" | ".", DatePart::Day) => Some(DatePart::Month),
            ("/" | "-" | ".", DatePart::Month) => Some(DatePart::Year),
            _ => None,
        };
        if let Some(next) = next {
            cx.stop_propagation();
            self.focus_date_part(next, window, cx);
        } else if part != DatePart::Month
            && ev.keystroke.key_char.as_deref().is_some_and(|c| !c.chars().any(char::is_control) && digits_of(c, 1).is_empty())
        {
            // Only digits belong here.
            cx.stop_propagation();
        }
    }

    fn on_date_month_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rtl = cx.global::<ThemeTokens>().dir.is_rtl();
        let Some(edit) = self.dates.edit.as_mut() else { return };
        let mods = ev.keystroke.modifiers;
        if mods.control || mods.platform || mods.alt {
            return;
        }
        let key = ev.keystroke.key.as_str();
        if let Some(line) = edit.menu {
            // Two columns of six below "No month".
            let to = match key {
                "up" => line.saturating_sub(1),
                "down" => (line + 1).min(12),
                "left" | "right" if (key == "right") != rtl => if (1..=6).contains(&line) { line + 6 } else { line },
                "left" | "right" => if line > 6 { line - 6 } else { line },
                "enter" | "space" => {
                    cx.stop_propagation();
                    self.pick_date_month(line, cx);
                    return;
                }
                "escape" => {
                    cx.stop_propagation();
                    edit.menu = None;
                    cx.notify();
                    return;
                }
                _ => line,
            };
            if matches!(key, "up" | "down" | "left" | "right") {
                cx.stop_propagation();
                edit.menu = Some(to);
                cx.notify();
                return;
            }
        }
        let month = edit.month;
        match key {
            "enter" => {
                cx.stop_propagation();
                self.commit_date_edit(true, cx);
            }
            "escape" => {
                cx.stop_propagation();
                self.cancel_field_edit(cx);
            }
            "down" | "up" => {
                cx.stop_propagation();
                let month = match (key, month) {
                    ("down", Some(m)) => Some((m + 1).min(12)),
                    (_, Some(m)) => Some((m - 1).max(1)),
                    ("down", None) => Some(1),
                    _ => None,
                };
                self.set_date_month(month, cx);
            }
            "backspace" | "delete" => {
                cx.stop_propagation();
                edit.month_typed.clear();
                self.set_date_month(None, cx);
            }
            "space" if edit.month_typed.is_empty() => {
                cx.stop_propagation();
                self.open_date_menu(cx);
            }
            "space" => {
                cx.stop_propagation();
                self.focus_date_part(DatePart::Year, window, cx);
            }
            _ => {
                let Some(typed) = ev.keystroke.key_char.as_deref().filter(|c| c.chars().all(char::is_alphanumeric))
                else {
                    return;
                };
                let digits = digits_of(typed, 1);
                let typed = if digits.is_empty() { typed } else { &digits };
                cx.stop_propagation();
                let month = type_month(&mut edit.month_typed, typed, month);
                if let (Some(line), Some(month)) = (edit.menu.as_mut(), month) {
                    *line = month as usize;
                }
                self.set_date_month(month, cx);
            }
        }
    }

    fn open_date_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = self.dates.edit.as_mut() {
            edit.menu = Some(edit.month.map_or(1, |m| m as usize));
            cx.notify();
        }
    }

    /// Take a line of the list of months: 0 is "No month".
    fn pick_date_month(&mut self, line: usize, cx: &mut Context<Self>) {
        if let Some(edit) = self.dates.edit.as_mut() {
            edit.menu = None;
            edit.month_typed.clear();
        }
        self.set_date_month((line > 0).then_some(line as u32), cx);
        cx.notify();
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

/// One date of the Info section, with its name.
pub(crate) fn render_date_row(
    view: &ItemPaneView,
    def: &InfoField,
    raw: &str,
    editing: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Div {
    let read_only = view.state.read(cx).is_active_library_readonly();
    let edit = view.dates.edit.as_ref().filter(|_| editing);
    let shown = view.dates.shown(raw);
    let as_text = edit.map_or(shown == ShownDate::Text, |edit| edit.as_text);

    let value = if as_text {
        render_date_text(view, def, raw, edit.is_some(), read_only, theme, cx)
    } else {
        let parts = match (edit, shown) {
            (Some(edit), _) => view.date_parts(edit, cx),
            (None, ShownDate::Fields(date)) => parts_of(date),
            (None, ShownDate::Text) => Parts::default(),
        };
        render_date_parts(view, def, raw, parts, edit, read_only, theme, cx)
    };

    let field = def.field.as_str();
    let line = div()
        .flex_row_dir(theme.dir)
        .items_start()
        .w_full()
        .gap(px(BUTTON_GAP))
        .child(value)
        .when(!read_only, |d| {
            let (icon_name, tip) = if as_text {
                ("calendar", tr(MsgId::ItemPaneDateUseFields))
            } else {
                ("pencil", tr(MsgId::ItemPaneDateWriteAsText))
            };
            let (field, stored) = (def.field.clone(), raw.to_owned());
            let id = SharedString::from(format!("ip-date-{field}-switch"));
            let name = id.clone();
            d.child(
                icon_button(id, icon_name, BUTTON_W, 12., false, false, theme)
                    .debug_selector(move || name.to_string())
                    .aria_label(tip.clone())
                    .tooltip(crate::header::text_tooltip(tip))
                    .on_click(cx.listener(move |this, _ev, window, cx| {
                        if as_text {
                            this.date_as_fields(&field, &stored, window, cx);
                        } else {
                            this.date_as_text(&field, &stored, window, cx);
                        }
                    })),
            )
        });
    let note = edit.and_then(|edit| render_date_note(view, edit, theme, cx));
    let body = div()
        .id(SharedString::from(format!("ip-date-{field}")))
        .flex()
        .flex_col()
        .w_full()
        .gap(px(3.))
        .when(edit.is_some(), |d| {
            d.track_focus(&view.dates.row_focus)
                // The keyboard can also be on the button or on one of the two readings.
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                    if ev.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.cancel_field_edit(cx);
                    }
                }))
                .on_mouse_down_out(cx.listener(|this, _ev, _window, cx| {
                // The list of months covers other rows, and a click next to it only closes it.
                if this.dates.edit.as_ref().is_some_and(|edit| edit.menu.is_none()) {
                    this.commit_date_edit(false, cx);
                }
            }))
        })
        .child(line)
        .when_some(note, |d, note| d.child(note))
        .into_any_element();

    let icon_name = info_field_icon(field);
    let pane_w = view.pane_size.get().0;
    let beside_name = pane_w - 2. * pane_pad_x(pane_w) - info_label_width(theme);
    if !as_text && beside_name < date_fields_width(theme) {
        // The name does not leave enough room: the fields get a line of their own.
        div()
            .flex()
            .flex_col()
            .w_full()
            .child(render_meta_row(&def.label, icon_name, div().into_any_element(), theme))
            .child(div().w_full().pb(px(2.)).child(body))
    } else {
        render_meta_row(&def.label, icon_name, body, theme)
    }
}

/// The least width of the three fields and the button.
fn date_fields_width(theme: &ThemeTokens) -> f32 {
    (DAY_W + MONTH_MIN_W + YEAR_W) * theme.scale + 2. * PART_GAP + BUTTON_GAP + BUTTON_W
}

/// A box that looks like the value of the other rows at rest.
fn rest_box(id: SharedString, read_only: bool, theme: &ThemeTokens) -> Stateful<Div> {
    let hover_bg = with_alpha(theme.muted, 0.6);
    let ring = focus_ring_shadows(theme);
    let name = id.clone();
    div()
        .id(id)
        .debug_selector(move || name.to_string())
        .min_w_0()
        .min_h(px(24.))
        .px(px(6.))
        .py(px(3.))
        .rounded(px(theme.radius_sm))
        .border_b_1()
        .border_color(theme.border_soft)
        .text_size(px(13. * theme.scale))
        .line_height(px(18. * theme.scale))
        .when(!read_only, |d| {
            d.tab_index(0).hover(move |s| s.bg(hover_bg)).focus_visible(move |s| s.shadow(ring))
        })
}

/// A box of the same size with the keyboard in it, or next to it.
fn edit_box(focused: bool, theme: &ThemeTokens) -> Div {
    div()
        .min_w_0()
        .px(px(5.))
        .pt(px(2.))
        .pb(px(3.))
        .rounded(px(theme.radius_sm))
        .border_1()
        .border_color(if focused { theme.ring } else { theme.border_soft })
        .bg(theme.background)
}

fn render_date_text(
    view: &ItemPaneView,
    def: &InfoField,
    raw: &str,
    editing: bool,
    read_only: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> AnyElement {
    if editing {
        return edit_box(true, theme).flex_1().child(view.field_input.clone()).into_any_element();
    }
    let rtl = is_rtl(raw);
    let (field, stored) = (def.field.clone(), raw.to_owned());
    rest_box(format!("ip-date-{field}-text").into(), read_only, theme)
        .role(Role::TextInput)
        .aria_label(def.label.clone())
        .aria_value(raw.to_owned())
        .flex_1()
        .text_color(theme.foreground)
        .when(rtl, |d| d.text_right())
        .child(bidi_isolate(raw, if rtl { Dir::Rtl } else { Dir::Ltr }))
        .when(!read_only, |d| {
            d.cursor(CursorStyle::IBeam).on_click(cx.listener(move |this, _ev, window, cx| {
                this.begin_field_edit(&field, stored.clone(), 13.0, window, cx);
            }))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_date_parts(
    view: &ItemPaneView,
    def: &InfoField,
    raw: &str,
    (day, month, year): Parts,
    edit: Option<&DateEdit>,
    read_only: bool,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> AnyElement {
    let sized = |d: Div, part: DatePart| match part {
        DatePart::Day => d.flex_none().w(px(DAY_W * theme.scale)),
        DatePart::Month => d.flex_1().min_w_0(),
        DatePart::Year => d.flex_none().w(px(YEAR_W * theme.scale)),
    };
    let row = div()
        .flex_row_dir(theme.dir)
        .items_start()
        .flex_1()
        .min_w_0()
        .gap(px(PART_GAP));
    let Some(edit) = edit else {
        let month = month.map(|m| month_name(m).to_string()).unwrap_or_default();
        return [(DatePart::Day, day), (DatePart::Month, month), (DatePart::Year, year)]
            .into_iter()
            .fold(row, |row, (part, value)| {
                let (field, stored) = (def.field.clone(), raw.to_owned());
                let empty = value.is_empty();
                let el = rest_box(format!("ip-date-{field}-{}", part.id()).into(), read_only, theme)
                    .role(if part == DatePart::Month { Role::ComboBox } else { Role::TextInput })
                    .aria_label(format!("{}, {}", def.label, part.name()))
                    .aria_value(value.clone())
                    .w_full()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    // Numbers stand on the left in every language, as in the text fields.
                    .when(empty || part == DatePart::Month, |d| d.text_start(theme.dir))
                    .text_color(if empty { with_alpha(theme.muted_foreground, 0.7) } else { theme.foreground })
                    .child(if empty { part.name() } else { value.into() })
                    .when(!read_only, |d| {
                        let cursor = if part == DatePart::Month { CursorStyle::PointingHand } else { CursorStyle::IBeam };
                        d.cursor(cursor).on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                            this.begin_date_edit(&field, &stored, part, window, cx);
                            if part == DatePart::Month && !ev.is_keyboard() {
                                this.open_date_menu(cx);
                            }
                        }))
                    });
                row.child(sized(div(), part).child(el))
            })
            .into_any_element();
    };

    let input = |part: DatePart, input: &Entity<ZnTextInput>, cx: &mut Context<ItemPaneView>| {
        sized(edit_box(edit.part == part && !edit.beside_parts, theme), part)
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _ev, _window, cx| this.date_part_focused(part, cx)))
            .child(input.clone())
    };
    let day = input(DatePart::Day, &view.dates.day, cx);
    let year = input(DatePart::Year, &view.dates.year, cx);
    row.track_focus(&view.dates.parts_focus)
    .capture_action(cx.listener(|this, _: &Paste, window, cx| {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            && this.paste_date(&text, window, cx)
        {
            cx.stop_propagation();
        }
    }))
    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_date_key(ev, window, cx)))
    .child(day)
    .child(sized(div(), DatePart::Month).relative().child(render_month_field(view, def, month, edit, theme, cx)).when_some(
        edit.menu,
        |d, line| d.children(render_month_menu(line, month, theme, cx)),
    ))
    .child(year)
    .into_any_element()
}

fn render_month_field(
    view: &ItemPaneView,
    def: &InfoField,
    month: Option<u32>,
    edit: &DateEdit,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> AnyElement {
    let name = month.map(month_name);
    let id = SharedString::from(format!("ip-date-{}-month", def.field));
    let selector = id.clone();
    edit_box(edit.part == DatePart::Month && !edit.beside_parts, theme)
        .id(id)
        .debug_selector(move || selector.to_string())
        .track_focus(&view.dates.month_focus)
        // Letters typed here are not shortcuts of the window.
        .key_context("ZnTextInput")
        .role(Role::ComboBox)
        .aria_label(format!("{}, {}", def.label, DatePart::Month.name()))
        .aria_value(name.clone().unwrap_or_default())
        .aria_expanded(edit.menu.is_some())
        .flex_row_dir(theme.dir)
        .items_center()
        .gap(px(4.))
        .w_full()
        .cursor_pointer()
        .text_size(px(13. * theme.scale))
        .line_height(px(18. * theme.scale))
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_date_month_key(ev, window, cx)))
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _ev, _window, cx| this.date_part_focused(DatePart::Month, cx)))
        .on_click(cx.listener(|this, ev: &gpui::ClickEvent, _window, cx| {
            // Enter and Space were handled as keys.
            if !ev.is_keyboard() {
                this.open_date_menu(cx);
            }
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_start(theme.dir)
                .text_color(if name.is_some() { theme.foreground } else { theme.muted_foreground })
                .child(name.unwrap_or_else(|| DatePart::Month.name())),
        )
        .child(icon("chevrons-up-down", 11., theme.muted_foreground))
        .into_any_element()
}

/// The list of months and, below it, a layer over the window: a click anywhere else closes the list.
fn render_month_menu(
    line: usize,
    month: Option<u32>,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> [AnyElement; 2] {
    let option = |n: usize, label: SharedString, cx: &mut Context<ItemPaneView>| {
        let chosen = month.map_or(0, |m| m as usize) == n;
        let hover_bg = theme.accent;
        div()
            .id(("ip-date-month", n))
            .debug_selector(move || format!("ip-date-month-{n}"))
            .role(Role::ListBoxOption)
            .aria_label(label.clone())
            .aria_selected(chosen)
            .flex_row_dir(theme.dir)
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(26. * theme.scale))
            .px(px(6.))
            .rounded(px(theme.radius_sm))
            .cursor_pointer()
            .when(chosen, |d| d.bg(theme.primary_soft))
            .when(line == n && !chosen, |d| d.bg(hover_bg))
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _ev, _window, cx| this.pick_date_month(n, cx)))
            .child(div().flex_none().w(px(12.)).when(chosen, |d| d.child(icon("check", 12., theme.primary))))
            .child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(12.5 * theme.scale))
                    .text_color(if n == 0 { theme.muted_foreground } else { theme.foreground })
                    .child(label),
            )
    };
    let column = |months: std::ops::RangeInclusive<usize>, cx: &mut Context<ItemPaneView>| {
        months.fold(div().flex().flex_col().flex_1().min_w_0(), |col, m| {
            col.child(option(m, month_name(m as u32), cx))
        })
    };
    let list = div()
        .id("ip-date-month-list")
        .role(Role::ListBox)
        .aria_label(DatePart::Month.name())
        .occlude()
        .flex()
        .flex_col()
        .w(px(216. * theme.scale))
        .p(px(4.))
        .rounded(px(theme.radius_md))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .shadow(theme.raised_shadow())
        // The keyboard stays in the month.
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(option(0, tr(MsgId::ItemPaneDateNoMonth), cx))
        .child(div().flex_none().h(px(1.)).my(px(4.)).bg(theme.border_soft))
        .child(div().flex_row_dir(theme.dir).child(column(1..=6, cx)).child(column(7..=12, cx)));
    let rtl = theme.dir.is_rtl();
    let backdrop = deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .id("ip-date-month-backdrop")
                .occlude()
                .size(px(20_000.))
                .on_any_mouse_down(cx.listener(|this, _ev, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Some(edit) = this.dates.edit.as_mut() {
                        edit.menu = None;
                    }
                    cx.notify();
                })),
        ),
    )
    .with_priority(1);
    let menu = div()
        .absolute()
        .top_full()
        .mt(px(4.))
        .when(rtl, |d| d.right_0())
        .when(!rtl, |d| d.left_0())
        .child(
            deferred(
                anchored()
                    .anchor(if rtl { Anchor::TopRight } else { Anchor::TopLeft })
                    .snap_to_window_with_margin(px(8.))
                    .child(list),
            )
            .with_priority(2),
        );
    [backdrop.into_any_element(), menu.into_any_element()]
}

/// The line below a date that is being edited, when there is something to say.
fn render_date_note(
    view: &ItemPaneView,
    edit: &DateEdit,
    theme: &ThemeTokens,
    cx: &mut Context<ItemPaneView>,
) -> Option<AnyElement> {
    let line = |text: SharedString, color| {
        div()
            .debug_selector(|| "ip-date-note".to_owned())
            .px(px(6.))
            .text_size(px(11. * theme.scale))
            .line_height(px(15. * theme.scale))
            .text_start(theme.dir)
            .text_color(color)
            .child(text)
            .into_any_element()
    };
    if let Some([now, other]) = edit.readings {
        let option = |n: usize, date: CalendarDate, note: MsgId, cx: &mut Context<ItemPaneView>| {
            let label = full_date(date);
            let hover_bg = theme.accent;
            let ring = focus_ring_shadows(theme);
            div()
                .id(("ip-date-reading", n))
                .debug_selector(move || format!("ip-date-reading-{n}"))
                .tab_index(0)
                .role(Role::Button)
                .aria_label(format!("{label}, {}", tr(note)))
                .flex_row_dir(theme.dir)
                .items_center()
                .gap(px(6.))
                .px(px(6.))
                .py(px(3.))
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .when(n == 0, |d| d.bg(theme.primary_soft))
                .hover(move |s| s.bg(hover_bg))
                .focus_visible(move |s| s.shadow(ring))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    let (day, month, year) = parts_of(Some(date));
                    if let Ok(value) = iso_date(&day, month, &year, this_year()) {
                        this.finish_date_edit(value, cx);
                    }
                }))
                .child(div().flex_none().w(px(12.)).when(n == 0, |d| d.child(icon("check", 12., theme.primary))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_start(theme.dir)
                        .text_size(px(12.5 * theme.scale))
                        .text_color(theme.foreground)
                        .child(label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(tr(note)),
                )
        };
        return Some(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .p(px(3.))
                .rounded(px(theme.radius_md))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .child(line(tr(MsgId::ItemPaneDateTwoWays), theme.muted_foreground))
                .child(option(0, now, MsgId::ItemPaneDateMonthFirst, cx))
                .child(option(1, other, MsgId::ItemPaneDateDayFirst, cx))
                .into_any_element(),
        );
    }
    if edit.as_text {
        return None;
    }
    let parts = view.date_parts(edit, cx);
    if let Some(problem) = impossible_day(&parts.0, parts.1, &parts.2).or(edit.problem) {
        return Some(line(problem.message(), theme.destructive));
    }
    (parts == Parts::default()).then(|| line(tr(MsgId::ItemPaneDateYearIsEnough), theme.muted_foreground))
}

#[cfg(test)]
mod tests {
    use super::*;

    const YEAR: i32 = 2027;

    #[test]
    fn a_date_is_in_the_fields_only_when_they_hold_all_of_it() {
        let fields = |s: &str| match shown_date(s, YEAR) {
            ShownDate::Fields(Some(d)) => Some((d.year, d.month, d.day)),
            _ => None,
        };
        for (raw, date) in [
            ("2026", (2026, None, None)),
            ("2026-05", (2026, Some(5), None)),
            ("2026-05-17", (2026, Some(5), Some(17))),
            ("2026-05-17T10:30:00Z", (2026, Some(5), Some(17))),
            ("May 17, 2024", (2024, Some(5), Some(17))),
            ("17th Sept. 2024", (2024, Some(9), Some(17))),
            ("03/04/2024", (2024, Some(3), Some(4))),
            ("05/05/05", (2005, Some(5), Some(5))),
            ("2019年5月3日", (2019, Some(5), Some(3))),
            ("Feb 30, 2023", (2023, Some(2), Some(30))),
        ] {
            assert_eq!(fields(raw), Some(date), "{raw}");
        }
        for raw in [
            "Spring 2026", "in press", "1995-96", "c. 1890", "1890?", "~1890", "2020-05/2020-06", "May-June 2020",
            "429 BCE", "may 94", "2024 (online)", "May",
        ] {
            assert_eq!(shown_date(raw, YEAR), ShownDate::Text, "{raw}");
        }
        assert_eq!(shown_date("  ", YEAR), ShownDate::Fields(None));
    }

    #[test]
    fn the_fields_are_saved_as_an_iso_date_or_say_why_not() {
        let iso = |d: &str, m: Option<u32>, y: &str| iso_date(d, m, y, YEAR);
        assert_eq!(iso("", None, ""), Ok(String::new()));
        assert_eq!(iso("", None, "1994"), Ok("1994".into()));
        assert_eq!(iso("", Some(5), "94"), Ok("1994-05".into()));
        assert_eq!(iso("7", Some(5), "26"), Ok("2026-05-07".into()));
        assert_eq!(iso("29", Some(2), "2024"), Ok("2024-02-29".into()));
        assert_eq!(iso("29", Some(2), "2023"), Err(DateProblem::NoSuchDay(29, 2, Some(2023))));
        assert_eq!(iso("0", Some(2), "2023"), Err(DateProblem::NoSuchDay(0, 2, Some(2023))));
        assert_eq!(iso("17", None, "1994"), Err(DateProblem::DayWithoutMonth));
        assert_eq!(iso("", Some(5), ""), Err(DateProblem::NoYear));
        for year in ["1", "199", "0000"] {
            assert_eq!(iso("", None, year), Err(DateProblem::YearDigits), "{year}");
        }
    }

    #[test]
    fn a_year_that_is_still_typed_makes_no_day_impossible() {
        for year in ["", "2", "20", "19", "202"] {
            assert_eq!(impossible_day("29", Some(2), year), None, "{year}");
        }
        assert_eq!(impossible_day("29", Some(2), "2023"), Some(DateProblem::NoSuchDay(29, 2, Some(2023))));
        assert_eq!(impossible_day("29", Some(2), "2024"), None);
        assert_eq!(impossible_day("31", Some(4), ""), Some(DateProblem::NoSuchDay(31, 4, None)));
    }

    #[test]
    fn letters_and_numbers_pick_the_month() {
        let typed = |keys: &str| {
            let (mut typed, mut month) = (String::new(), None);
            for key in keys.chars() {
                month = type_month(&mut typed, &key.to_string(), month);
            }
            month
        };
        for (keys, month) in [
            ("m", 3), ("may", 5), ("mm", 5), ("mmm", 3), ("j", 1), ("jul", 7), ("jjj", 7), ("sept", 9), ("5", 5),
            ("05", 5), ("12", 12), ("13", 3), ("xd", 12), ("MAY", 5),
        ] {
            assert_eq!(typed(keys), Some(month), "{keys}");
        }
        assert_eq!(typed("x"), None);
    }

    #[test]
    fn digits_of_other_keyboards_count() {
        assert_eq!(digits_of("١٩٩٤", 4), "1994");
        assert_eq!(digits_of("a17b5", 2), "17");
    }
}
