//! Routines: a prompt pi runs in one session again and again while the app
//! is open. A routine is the app's own data (the state file); every run is an
//! ordinary message in an ordinary pi session, so the history stays readable
//! from the terminal.
//!
//! A run that is missed is not caught up. Runs are counted from the routine's
//! last run, or from when the app started or the routine was changed, whichever
//! is later.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::platform::{self, LocalTime};

/// The longest interval, so the wait never overflows a clock.
const MAX_MINUTES: u32 = 60 * 24 * 366;
const DAY_MS: i64 = 86_400_000;

/// What `/routine` does; shown when its arguments make no sense.
pub const USAGE: &str = "Usage: /routine <when> <prompt>, with when = 30m, hourly, every 2h, daily 09:00 or weekly mon 09:00. \
 /routine pause, /routine resume and /routine off manage the routine of this session.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// Every so many minutes.
    Interval(u32),
    /// Every day, this many minutes after local midnight.
    Daily(u16),
    /// Every week on this weekday (0 is Monday) at that many minutes after
    /// local midnight.
    Weekly(u8, u16),
}

impl Schedule {
    pub fn label(self) -> String {
        match self {
            Self::Interval(60) => "Hourly".to_string(),
            Self::Interval(minutes) if minutes % 60 == 0 => {
                format!("Every {} hours", minutes / 60)
            }
            Self::Interval(1) => "Every minute".to_string(),
            Self::Interval(minutes) => format!("Every {minutes} minutes"),
            Self::Daily(minute) => format!("Daily at {}", clock_label(minute)),
            Self::Weekly(day, minute) => format!(
                "Weekly on {} at {}",
                weekday_label(day),
                clock_label(minute)
            ),
        }
    }

    /// The first run after `after`.
    pub fn next(self, after: SystemTime) -> SystemTime {
        match self {
            Self::Interval(minutes) => after
                .checked_add(Duration::from_secs(minutes as u64 * 60))
                .unwrap_or(after),
            Self::Daily(minute) => system_time(next_local(None, minute, unix_ms(after))),
            Self::Weekly(day, minute) => system_time(next_local(Some(day), minute, unix_ms(after))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routine {
    pub workspace: PathBuf,
    pub session: PathBuf,
    pub prompt: String,
    pub schedule: Schedule,
    pub paused: bool,
    /// When a run last started, Unix ms.
    pub last_run: Option<i64>,
    /// Runs are counted from here: the last run, or when the app started or
    /// the routine was changed. Not saved.
    pub since: i64,
}

impl Routine {
    pub fn next_run(&self) -> SystemTime {
        self.schedule.next(system_time(self.since))
    }

    /// Whether the next run's time has passed at `now` (Unix ms).
    pub fn is_due(&self, now: i64) -> bool {
        unix_ms(self.next_run()) <= now
    }
}

pub fn system_time(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms.max(0) as u64)
}

/// What `/routine …` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Set { schedule: Schedule, prompt: String },
    Pause,
    Resume,
    Remove,
    Status,
}

pub fn parse(arguments: &str) -> Result<Command, String> {
    let arguments = arguments.trim();
    let mut words = arguments.split_whitespace();
    let Some(first) = words.next() else {
        return Ok(Command::Status);
    };
    match first {
        "pause" => return Ok(Command::Pause),
        "resume" | "start" => return Ok(Command::Resume),
        "off" | "stop" | "remove" => return Ok(Command::Remove),
        "status" => return Ok(Command::Status),
        _ => {}
    }
    // The prompt keeps its own spacing: cut words off the front instead.
    let after = |upto: &str| arguments.strip_prefix(upto).unwrap_or("").trim_start();
    let usage = || USAGE.to_string();
    let (schedule, rest) = match first {
        "every" => {
            let second = words.next().ok_or_else(usage)?;
            let minutes = parse_interval(second).ok_or_else(usage)?;
            (
                Schedule::Interval(minutes),
                after(&format!("{first} {second}")),
            )
        }
        "daily" => {
            let at = words.next().ok_or_else(usage)?;
            let minute = parse_clock(at).ok_or_else(usage)?;
            (Schedule::Daily(minute), after(&format!("{first} {at}")))
        }
        "weekly" => {
            let day_text = words.next().ok_or_else(usage)?;
            let at = words.next().ok_or_else(usage)?;
            let day = parse_weekday(day_text).ok_or_else(usage)?;
            let minute = parse_clock(at).ok_or_else(usage)?;
            (
                Schedule::Weekly(day, minute),
                after(&format!("{first} {day_text} {at}")),
            )
        }
        other => {
            let minutes = parse_interval(other).ok_or_else(usage)?;
            (Schedule::Interval(minutes), after(other))
        }
    };
    let prompt = rest.trim();
    if prompt.is_empty() {
        return Err("What should pi do? Put the prompt after the schedule.".to_string());
    }
    Ok(Command::Set {
        schedule,
        prompt: prompt.to_string(),
    })
}

pub fn to_json(routine: &Routine) -> Value {
    let schedule = match routine.schedule {
        Schedule::Interval(minutes) => json!({ "everyMinutes": minutes }),
        Schedule::Daily(minute) => json!({ "dailyAt": minute }),
        Schedule::Weekly(day, minute) => json!({ "weeklyOn": [day, minute] }),
    };
    json!({
        "workspace": routine.workspace,
        "session": routine.session,
        "prompt": routine.prompt,
        "schedule": schedule,
        "paused": routine.paused,
        "lastRun": routine.last_run,
    })
}

/// A routine from the state file. `now` is when its runs are counted from.
pub fn from_json(value: &Value, now: i64) -> Option<Routine> {
    let schedule = match &value["schedule"] {
        schedule if schedule["everyMinutes"].is_u64() => {
            Schedule::Interval(u32::try_from(schedule["everyMinutes"].as_u64()?).ok()?)
        }
        schedule if schedule["dailyAt"].is_u64() => {
            Schedule::Daily(u16::try_from(schedule["dailyAt"].as_u64()?).ok()?)
        }
        schedule if schedule["weeklyOn"].is_array() => {
            let day = u8::try_from(schedule["weeklyOn"][0].as_u64()?).ok()?;
            let minute = u16::try_from(schedule["weeklyOn"][1].as_u64()?).ok()?;
            Schedule::Weekly(day, minute)
        }
        _ => return None,
    };
    Some(Routine {
        workspace: PathBuf::from(value["workspace"].as_str()?),
        session: PathBuf::from(value["session"].as_str()?),
        prompt: value["prompt"].as_str()?.to_string(),
        schedule,
        paused: value["paused"].as_bool().unwrap_or(false),
        last_run: value["lastRun"].as_i64(),
        since: now,
    })
}

/// "in 5 min", "in 3 h", "in 2 d": how long until `target`.
pub fn countdown(target: SystemTime) -> String {
    let Ok(wait) = target.duration_since(SystemTime::now()) else {
        return "now".to_string();
    };
    match wait.as_secs() {
        0..60 => "in under a minute".to_string(),
        60..3_600 => format!("in {} min", wait.as_secs() / 60),
        3_600..86_400 => format!("in {} h", wait.as_secs() / 3_600),
        _ => format!("in {} d", wait.as_secs() / 86_400),
    }
}

pub fn now_ms() -> i64 {
    unix_ms(SystemTime::now())
}

fn unix_ms(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// `9:00` or `09:00`: minutes after midnight.
fn parse_clock(text: &str) -> Option<u16> {
    let (hour, minute) = text.split_once(':')?;
    let hour: u16 = hour.parse().ok()?;
    let minute: u16 = minute.parse().ok()?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

fn parse_weekday(text: &str) -> Option<u8> {
    Some(match text.to_ascii_lowercase().as_str() {
        "mon" | "monday" => 0,
        "tue" | "tues" | "tuesday" => 1,
        "wed" | "wednesday" => 2,
        "thu" | "thur" | "thurs" | "thursday" => 3,
        "fri" | "friday" => 4,
        "sat" | "saturday" => 5,
        "sun" | "sunday" => 6,
        _ => return None,
    })
}

/// `30m`, `1h`, `2h30m` or `hourly`, in minutes.
fn parse_interval(text: &str) -> Option<u32> {
    let text = text.to_ascii_lowercase();
    if text == "hourly" {
        return Some(60);
    }
    let mut minutes = 0u32;
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let value: u32 = digits.parse().ok()?;
        rest = rest.get(digits.len()..)?;
        let unit = rest.chars().next()?;
        minutes += match unit {
            'm' => value,
            'h' => value * 60,
            _ => return None,
        };
        rest = rest.get(1..)?;
    }
    (1..=MAX_MINUTES).contains(&minutes).then_some(minutes)
}

fn clock_label(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn weekday_label(day: u8) -> &'static str {
    match day {
        0 => "Monday",
        1 => "Tuesday",
        2 => "Wednesday",
        3 => "Thursday",
        4 => "Friday",
        5 => "Saturday",
        _ => "Sunday",
    }
}

/// Days since 1970-01-01 of a Gregorian date.
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = if month <= 2 {
        year as i64 - 1
    } else {
        year as i64
    };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let march_based = (month as i64 + 9) % 12;
    let day_of_year = (153 * march_based + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// 0 is Monday; 1970-01-01 was a Thursday.
fn weekday_of(days: i64) -> u8 {
    (days + 3).rem_euclid(7) as u8
}

/// The local clock read as if it were UTC, in Unix ms.
fn wall(local: LocalTime) -> i64 {
    days_from_civil(local.year, local.month, local.day) * DAY_MS
        + i64::from(local.hour) * 3_600_000
        + i64::from(local.minute) * 60_000
        + i64::from(local.second) * 1_000
}

/// The first moment after `after` (Unix ms) that the local clock shows at
/// `minute` after midnight, on `weekday` or on any day when that is `None`.
fn next_local(weekday: Option<u8>, minute: u16, after: i64) -> i64 {
    let local = platform::local_time(after);
    // By how much the local clock is ahead of UTC.
    let offset = wall(local) - after;
    let mut days = days_from_civil(local.year, local.month, local.day);
    loop {
        if weekday.is_none_or(|wanted| weekday_of(days) == wanted) {
            let candidate = days * DAY_MS + i64::from(minute) * 60_000 - offset;
            if candidate > after {
                // The offset is another one when summer time began or ended
                // in between: the local clock then shows another minute.
                let shown = platform::local_time(candidate);
                let shown_minute = i64::from(shown.hour) * 60 + i64::from(shown.minute);
                return candidate + (i64::from(minute) - shown_minute) * 60_000;
            }
        }
        days += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(ms: i64) -> (u8, u16) {
        let time = platform::local_time(ms);
        (
            weekday_of(days_from_civil(time.year, time.month, time.day)),
            (time.hour * 60 + time.minute) as u16,
        )
    }

    #[test]
    fn arguments_pick_a_schedule_and_keep_the_prompt() {
        let set = |arguments: &str| match parse(arguments) {
            Ok(Command::Set { schedule, prompt }) => (schedule, prompt),
            other => panic!("{arguments}: {other:?}"),
        };
        assert_eq!(
            set("30m Check the build"),
            (Schedule::Interval(30), "Check the build".into())
        );
        assert_eq!(
            set("hourly  Status?"),
            (Schedule::Interval(60), "Status?".into())
        );
        assert_eq!(
            set("every 2h Do  it"),
            (Schedule::Interval(120), "Do  it".into())
        );
        assert_eq!(
            set("2h30m Report"),
            (Schedule::Interval(150), "Report".into())
        );
        assert_eq!(
            set("daily 9:00 Plan the day"),
            (Schedule::Daily(540), "Plan the day".into())
        );
        assert_eq!(
            set("weekly Monday 18:30 Write the week note"),
            (Schedule::Weekly(0, 1110), "Write the week note".into())
        );
    }

    #[test]
    fn arguments_manage_the_routine_or_explain() {
        assert_eq!(parse(""), Ok(Command::Status));
        assert_eq!(parse(" pause "), Ok(Command::Pause));
        assert_eq!(parse("resume"), Ok(Command::Resume));
        assert_eq!(parse("off"), Ok(Command::Remove));
        assert!(parse("daily 25:00 x").is_err());
        assert!(parse("daily 9:00").is_err());
        assert!(parse("weekly soon 9:00 x").is_err());
        assert!(parse("sometimes x").is_err());
        assert!(parse("0m x").is_err());
    }

    #[test]
    fn labels_read_as_a_person_would_say_them() {
        assert_eq!(Schedule::Interval(60).label(), "Hourly");
        assert_eq!(Schedule::Interval(180).label(), "Every 3 hours");
        assert_eq!(Schedule::Interval(1).label(), "Every minute");
        assert_eq!(Schedule::Interval(45).label(), "Every 45 minutes");
        assert_eq!(Schedule::Daily(540).label(), "Daily at 09:00");
        assert_eq!(Schedule::Weekly(6, 75).label(), "Weekly on Sunday at 01:15");
    }

    #[test]
    fn dates_convert_both_ways() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 11), 20_798);
        assert_eq!(weekday_of(days_from_civil(1970, 1, 1)), 3);
        assert_eq!(weekday_of(days_from_civil(2026, 12, 11)), 4);
        assert_eq!(
            days_from_civil(2000, 3, 1) - days_from_civil(2000, 2, 28),
            2
        );
        assert_eq!(
            days_from_civil(1900, 3, 1) - days_from_civil(1900, 2, 28),
            1
        );
    }

    #[test]
    fn a_daily_routine_runs_at_the_next_local_time() {
        // A fixed moment, so the test does not depend on when it runs.
        let after = 1_800_000_000_000;
        let next = next_local(None, 9 * 60, after);
        assert!(next > after && next < after + DAY_MS);
        assert_eq!(local(next), (local(next).0, 540));
        // The same time tomorrow when today's has passed.
        let again = next_local(None, 9 * 60, next);
        assert_eq!(again - next, DAY_MS);
    }

    #[test]
    fn a_weekly_routine_lands_on_its_weekday() {
        let after = 1_800_000_000_000;
        for day in 0..7 {
            let next = next_local(Some(day), 8 * 60 + 30, after);
            assert!(next > after && next <= after + 7 * DAY_MS);
            assert_eq!(local(next), (day, 510));
        }
    }

    #[test]
    fn routines_survive_the_state_file() {
        let now = 1_800_000_000_000;
        let routine = Routine {
            workspace: PathBuf::from("/projects/app"),
            session: PathBuf::from("/sessions/app/one.jsonl"),
            prompt: "Summarize yesterday".to_string(),
            schedule: Schedule::Weekly(1, 600),
            paused: true,
            last_run: Some(now - 5),
            since: now,
        };
        assert_eq!(from_json(&to_json(&routine), now), Some(routine.clone()));
        let daily = Routine {
            schedule: Schedule::Daily(540),
            paused: false,
            last_run: None,
            ..routine
        };
        assert_eq!(from_json(&to_json(&daily), now), Some(daily));
        assert!(from_json(&json!({ "schedule": "often" }), now).is_none());
    }

    #[test]
    fn an_interval_counts_from_the_last_run() {
        let after = system_time(1_800_000_000_000);
        assert_eq!(
            Schedule::Interval(90).next(after),
            system_time(1_800_000_000_000 + 90 * 60_000)
        );
        assert_eq!(
            Schedule::Interval(u32::MAX).next(after),
            after + Duration::from_secs(u32::MAX as u64 * 60)
        );
    }
}
