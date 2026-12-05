//! POSIX cron expression parsing, UTC schedule calculation, and OS scheduler export.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;

use crate::diagnostics::{Diagnostic, DiagnosticCategory};
use crate::model::ScheduleSpec;

/// Parsed 5-field POSIX cron schedule (`min hour dom month dow`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CronExpr {
    pub raw: String,
    minutes: BTreeSet<u8>,
    hours: BTreeSet<u8>,
    dom: BTreeSet<u8>,
    dom_wildcard: bool,
    months: BTreeSet<u8>,
    dow: BTreeSet<u8>,
    dow_wildcard: bool,
}

/// One upcoming scheduled execution timestamp in UTC.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ScheduledRun {
    pub unix_seconds: i64,
    pub utc_rfc3339: String,
}

/// OS scheduler export formats supported by `vh schedule export`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduleExportTarget {
    Systemd,
    Cron,
    Launchd,
    TaskScheduler,
}

impl ScheduleExportTarget {
    /// Parses a target name (`systemd`, `cron`, `launchd`, `taskscheduler`).
    ///
    /// # Errors
    ///
    /// Returns a usage diagnostic if unknown.
    pub fn parse(raw: &str) -> Result<Self, Diagnostic> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "systemd" => Ok(Self::Systemd),
            "cron" | "crontab" => Ok(Self::Cron),
            "launchd" => Ok(Self::Launchd),
            "taskscheduler" | "task-scheduler" | "windows" => Ok(Self::TaskScheduler),
            other => Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH205",
                format!(
                    "unknown schedule export target {other:?}; expected systemd, cron, launchd, or taskscheduler"
                ),
            )),
        }
    }
}

/// Broken-down UTC calendar timestamp.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UtcDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Sunday = 0 ..= Saturday = 6.
    pub weekday: u8,
}

impl UtcDateTime {
    /// Converts Unix epoch seconds to UTC calendar components.
    #[must_use]
    pub fn from_unix_seconds(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let sod = secs.rem_euclid(86_400);
        let hour = u8::try_from(sod / 3_600).unwrap_or(0);
        let minute = u8::try_from((sod % 3_600) / 60).unwrap_or(0);
        let second = u8::try_from(sod % 60).unwrap_or(0);
        // 1970-01-01 was Thursday (4).
        let weekday = u8::try_from((days + 4).rem_euclid(7)).unwrap_or(0);

        // Howard Hinnant's civil-from-days algorithm.
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = i32::try_from(y + i64::from(m <= 2)).unwrap_or(1970);
        let month = u8::try_from(m).unwrap_or(1);
        let day = u8::try_from(d).unwrap_or(1);

        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            weekday,
        }
    }

    /// Formats as UTC RFC-3339 (`YYYY-MM-DDTHH:MM:SSZ`).
    #[must_use]
    pub fn to_rfc3339(self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

impl CronExpr {
    /// Parses a 5-field POSIX cron expression or macro (`@hourly`, `@daily`, etc.).
    ///
    /// # Errors
    ///
    /// Returns a validation diagnostic (`VH370`) if syntax or field ranges are invalid.
    pub fn parse(expr: &str) -> Result<Self, Diagnostic> {
        let trimmed = expr.trim();
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            _ => trimmed,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH370",
                format!(
                    "invalid cron expression {expr:?}: expected 5 fields (min hour dom month dow)"
                ),
            ));
        }

        let (minutes, _) = parse_field(fields[0], 0, 59, false, parse_num_only)?;
        let (hours, _) = parse_field(fields[1], 0, 23, false, parse_num_only)?;
        let (day_of_month, any_month_day) = parse_field(fields[2], 1, 31, false, parse_num_only)?;
        let (months, _) = parse_field(fields[3], 1, 12, false, parse_month)?;
        let (weekdays, any_weekday) = parse_field(fields[4], 0, 7, true, parse_weekday)?;

        Ok(Self {
            raw: trimmed.to_owned(),
            minutes,
            hours,
            dom: day_of_month,
            dom_wildcard: any_month_day,
            months,
            dow: weekdays,
            dow_wildcard: any_weekday,
        })
    }

    /// Evaluates whether `dt` matches this cron schedule.
    #[must_use]
    pub fn matches_datetime(&self, dt: UtcDateTime) -> bool {
        if !self.minutes.contains(&dt.minute)
            || !self.hours.contains(&dt.hour)
            || !self.months.contains(&dt.month)
        {
            return false;
        }
        self.matches_day(dt)
    }

    fn matches_day(&self, dt: UtcDateTime) -> bool {
        let matched_day = self.dom.contains(&dt.day);
        let matched_weekday = self.dow.contains(&dt.weekday);
        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (false, true) => matched_day,
            (true, false) => matched_weekday,
            (false, false) => matched_day || matched_weekday,
        }
    }

    /// Computes up to `count` upcoming UTC execution times strictly after `from_unix_seconds`.
    #[must_use]
    pub fn next_runs(&self, from_unix_seconds: i64, count: usize) -> Vec<ScheduledRun> {
        let mut results = Vec::with_capacity(count);
        if count == 0 {
            return results;
        }
        let mut cursor = (from_unix_seconds.div_euclid(60) + 1) * 60;
        // Scan up to 8 years to handle Feb 29 leap-day crons.
        let limit = cursor + 8 * 366 * 86_400;

        while cursor < limit && results.len() < count {
            let dt = UtcDateTime::from_unix_seconds(cursor);
            if !self.months.contains(&dt.month) || !self.matches_day(dt) {
                // Skip straight to midnight of the next UTC day.
                let sod = cursor.rem_euclid(86_400);
                cursor += 86_400 - sod;
                continue;
            }
            if !self.hours.contains(&dt.hour) {
                let rem_in_hour = cursor.rem_euclid(3_600);
                cursor += 3_600 - rem_in_hour;
                continue;
            }
            if self.minutes.contains(&dt.minute) {
                results.push(ScheduledRun {
                    unix_seconds: cursor,
                    utc_rfc3339: dt.to_rfc3339(),
                });
            }
            cursor += 60;
        }
        results
    }

    /// Returns true if `from_unix_seconds` falls within the matching minute window.
    #[must_use]
    pub fn matches_unix_minute(&self, unix_seconds: i64) -> bool {
        self.matches_datetime(UtcDateTime::from_unix_seconds(unix_seconds))
    }
}

/// Renders an OS scheduler definition (`systemd`, `cron`, `launchd`, or `taskscheduler`).
///
/// # Errors
///
/// Returns diagnostics if the underlying cron expression is invalid.
pub fn render_schedule_export(
    unit_id: &str,
    is_job: bool,
    spec: &ScheduleSpec,
    project_root: &Path,
    target: ScheduleExportTarget,
) -> Result<String, Diagnostic> {
    let parsed = CronExpr::parse(&spec.cron)?;
    let root_str = project_root.to_string_lossy();
    let subcmd = if is_job { "job run" } else { "run" };
    let cli_cmd = format!("vh --project {root_str:?} {subcmd} {unit_id}");
    let sanitized = unit_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();

    Ok(match target {
        ScheduleExportTarget::Cron => {
            format!(
                "{} cd {root_str:?} && {cli_cmd}\n",
                canonical_five_fields(&parsed.raw)
            )
        }
        ScheduleExportTarget::Systemd => {
            let calendar = systemd_on_calendar(&parsed.raw);
            format!(
                "# vaelhearth-{sanitized}.service\n[Unit]\nDescription=Vaelhearth scheduled {unit_id}\n\n[Service]\nType=oneshot\nWorkingDirectory={root_str}\nExecStart=/usr/bin/env {cli_cmd}\n\n# vaelhearth-{sanitized}.timer\n[Unit]\nDescription=Timer for Vaelhearth {unit_id}\n\n[Timer]\nOnCalendar={calendar}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
            )
        }
        ScheduleExportTarget::Launchd => {
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>dev.vaelhearth.{sanitized}</string>\n  <key>WorkingDirectory</key>\n  <string>{root_str}</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>/usr/bin/env</string>\n    <string>vh</string>\n    <string>{}</string>\n    <string>{}</string>\n  </array>\n  <key>StartInterval</key>\n  <integer>60</integer>\n</dict>\n</plist>\n",
                if is_job { "job" } else { "run" },
                if is_job {
                    format!("run {unit_id}")
                } else {
                    unit_id.to_owned()
                }
            )
        }
        ScheduleExportTarget::TaskScheduler => {
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n  <RegistrationInfo>\n    <Description>Vaelhearth scheduled {unit_id}</Description>\n  </RegistrationInfo>\n  <Actions Context=\"Author\">\n    <Exec>\n      <Command>vh.exe</Command>\n      <Arguments>{subcmd} {unit_id}</Arguments>\n      <WorkingDirectory>{root_str}</WorkingDirectory>\n    </Exec>\n  </Actions>\n</Task>\n"
            )
        }
    })
}

fn canonical_five_fields(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        _ => raw.trim(),
    }
}

fn systemd_on_calendar(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => "yearly".to_owned(),
        "@monthly" => "monthly".to_owned(),
        "@weekly" => "weekly".to_owned(),
        "@daily" | "@midnight" => "daily".to_owned(),
        "@hourly" => "hourly".to_owned(),
        other => format!("*-*-* {other}"),
    }
}

fn parse_field(
    raw: &str,
    min: u8,
    max: u8,
    wrap_sunday: bool,
    parse_val: fn(&str) -> Option<u8>,
) -> Result<(BTreeSet<u8>, bool), Diagnostic> {
    let mut set = BTreeSet::new();
    let wildcard = raw == "*";
    for item in raw.split(',') {
        if item.is_empty() {
            return Err(cron_err(raw, "empty item in cron field"));
        }
        let (range_part, step) = match item.split_once('/') {
            Some((r, s)) => {
                let st: u8 = s.parse().map_err(|_| cron_err(raw, "invalid cron step"))?;
                if st == 0 {
                    return Err(cron_err(raw, "cron step must be >= 1"));
                }
                (r, st)
            }
            None => (item, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let sa = parse_val(a).ok_or_else(|| cron_err(raw, "invalid cron range start"))?;
            let eb = parse_val(b).ok_or_else(|| cron_err(raw, "invalid cron range end"))?;
            if sa < min || eb > max || sa > eb {
                return Err(cron_err(raw, "cron range out of bounds"));
            }
            (sa, eb)
        } else {
            let v = parse_val(range_part).ok_or_else(|| cron_err(raw, "invalid cron value"))?;
            if v < min || v > max {
                return Err(cron_err(raw, "cron value out of bounds"));
            }
            if step == 1 { (v, v) } else { (v, max) }
        };
        let mut cur = start;
        while cur <= end {
            let normalized = if wrap_sunday && cur == 7 { 0 } else { cur };
            set.insert(normalized);
            match cur.checked_add(step) {
                Some(n) => cur = n,
                None => break,
            }
        }
    }
    Ok((set, wildcard))
}

fn parse_num_only(s: &str) -> Option<u8> {
    s.parse().ok()
}

fn parse_month(s: &str) -> Option<u8> {
    if let Ok(n) = s.parse::<u8>() {
        return Some(n);
    }
    match s.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_weekday(s: &str) -> Option<u8> {
    if let Ok(n) = s.parse::<u8>() {
        return Some(n);
    }
    match s.to_ascii_lowercase().as_str() {
        "sun" => Some(0),
        "mon" => Some(1),
        "tue" => Some(2),
        "wed" => Some(3),
        "thu" => Some(4),
        "fri" => Some(5),
        "sat" => Some(6),
        _ => None,
    }
}

fn cron_err(field: &str, msg: &str) -> Diagnostic {
    Diagnostic::new(
        DiagnosticCategory::Validation,
        "VH370",
        format!("{msg} in {field:?}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macros_steps_and_computes_utc_runs() {
        let expr = CronExpr::parse("*/15 9-11 * * mon-fri").unwrap();
        // 2026-01-05 09:00:00Z is Monday -> epoch 1767603600? Let's test via UtcDateTime epoch math.
        let runs = expr.next_runs(1_767_600_000, 3);
        assert_eq!(runs.len(), 3);
        for run in &runs {
            let dt = UtcDateTime::from_unix_seconds(run.unix_seconds);
            assert!((9..=11).contains(&dt.hour));
            assert_eq!(dt.minute % 15, 0);
            assert!((1..=5).contains(&dt.weekday));
        }

        let daily = CronExpr::parse("@daily").unwrap();
        let next = daily.next_runs(0, 2);
        assert_eq!(next[0].utc_rfc3339, "1970-01-02T00:00:00Z");
        assert_eq!(next[1].utc_rfc3339, "1970-01-03T00:00:00Z");
    }

    #[test]
    fn rejects_invalid_cron_and_exports_all_targets() {
        assert!(CronExpr::parse("not a cron").is_err());
        assert!(CronExpr::parse("99 * * * *").is_err());

        let spec = ScheduleSpec {
            cron: "@hourly".into(),
            ..ScheduleSpec::default()
        };
        let root = Path::new("/srv/app");
        for target in [
            ScheduleExportTarget::Systemd,
            ScheduleExportTarget::Cron,
            ScheduleExportTarget::Launchd,
            ScheduleExportTarget::TaskScheduler,
        ] {
            let rendered = render_schedule_export("nightly", true, &spec, root, target).unwrap();
            assert!(rendered.contains("nightly"));
        }
    }
}
