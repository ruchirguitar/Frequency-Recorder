//! How busy each frequency has been: transmissions (overs) per day and per hour
//! of the day, counted from the recordings' segment logs.
//!
//! Hours and days are the viewer's local time: the caller passes its UTC offset,
//! because the backend has no time zone database and a phone on the network may
//! be in a different zone from the PC.

use crate::recordings::Recording;
use serde::Serialize;

#[derive(Debug, Serialize, PartialEq)]
pub struct DayCount {
    /// YYYY-MM-DD, local.
    pub date: String,
    pub count: u32,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct FreqActivity {
    /// "145.400", as the recordings folder names it.
    pub freq: String,
    pub name: Option<String>,
    pub last_heard_unix: Option<f64>,
    pub today: u32,
    /// Today and the 6 days before.
    pub week: u32,
    /// Overs by local hour of day (0-23) over the same 7 days.
    pub hourly: [u32; 24],
    /// Oldest first, ending today.
    pub daily: Vec<DayCount>,
}

/// `frequencies` is the station's (freq, name) list, shown first and in that
/// order even when quiet; frequencies that only appear in old recordings follow.
pub fn summarize(recs: &[Recording], frequencies: &[(String, String)], now_unix: f64, utc_offset_sec: i64, days: u32) -> Vec<FreqActivity> {
    let days = days.max(7) as i64;
    let local_day = |unix: f64| ((unix as i64) + utc_offset_sec).div_euclid(86400);
    let today = local_day(now_unix);
    let first = today - days + 1;

    let mut out: Vec<FreqActivity> = frequencies
        .iter()
        .map(|(freq, name)| empty(freq, (!name.is_empty()).then(|| name.clone()), first, days))
        .collect();

    for rec in recs.iter().filter(|r| !r.freq.is_empty()) {
        let idx = match out.iter().position(|a| a.freq == rec.freq) {
            Some(i) => i,
            None => {
                out.push(empty(&rec.freq, None, first, days));
                out.len() - 1
            }
        };
        let a = &mut out[idx];
        let starts: Vec<f64> = if rec.overs.is_empty() { vec![rec.start_unix] } else { rec.overs.iter().map(|o| o.start_unix).collect() };
        for t in starts {
            a.last_heard_unix = Some(a.last_heard_unix.map_or(t, |l| l.max(t)));
            let day = local_day(t);
            if day < first || day > today {
                continue;
            }
            a.daily[(day - first) as usize].count += 1;
            if day == today {
                a.today += 1;
            }
            if day > today - 7 {
                a.week += 1;
                let hour = ((t as i64) + utc_offset_sec).rem_euclid(86400) / 3600;
                a.hourly[hour as usize] += 1;
            }
        }
    }
    out
}

fn empty(freq: &str, name: Option<String>, first_day: i64, days: i64) -> FreqActivity {
    FreqActivity {
        freq: freq.to_string(),
        name,
        last_heard_unix: None,
        today: 0,
        week: 0,
        hourly: [0; 24],
        daily: (first_day..first_day + days).map(|d| DayCount { date: civil_date(d), count: 0 }).collect(),
    }
}

/// YYYY-MM-DD for a count of days since 1970-01-01 (Howard Hinnant's civil_from_days).
fn civil_date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recordings::Over;

    // 2026-12-21 12:00:00 UTC
    const NOW: f64 = 1_797_854_400.0;
    const IST: i64 = 19_800; // UTC+5:30

    fn rec(freq: &str, overs_unix: &[f64]) -> Recording {
        Recording {
            path: format!("{freq}/x.mp3"),
            freq: freq.into(),
            net: None,
            start_unix: overs_unix.first().copied().unwrap_or(0.0),
            duration_sec: None,
            bytes: 0,
            overs: overs_unix.iter().map(|&t| Over { start_unix: t, offset_sec: 0.0, duration_sec: 1.0 }).collect(),
        }
    }

    #[test]
    fn dates_from_day_numbers() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(20_808), "2026-12-21");
        assert_eq!(civil_date(-1), "1969-12-31");
    }

    #[test]
    fn counts_overs_by_local_day_and_hour() {
        let h = 3600.0;
        // 07:15 IST today is 01:45 UTC; 23:30 IST yesterday is 18:00 UTC yesterday.
        let today_0715 = NOW - 12.0 * h + 1.75 * h;
        let yesterday_2330 = NOW - 18.0 * h;
        let ten_days_ago = NOW - 10.0 * 24.0 * h;
        let recs = vec![
            rec("145.400", &[today_0715, today_0715 + 20.0, today_0715 + 40.0]),
            rec("145.400", &[yesterday_2330]),
            rec("145.400", &[ten_days_ago]),
        ];
        let freqs = vec![("145.400".to_string(), "GIAR net".to_string()), ("145.500".to_string(), String::new())];
        let a = summarize(&recs, &freqs, NOW, IST, 14);

        assert_eq!(a.len(), 2);
        let net = &a[0];
        assert_eq!(net.name.as_deref(), Some("GIAR net"));
        assert_eq!((net.today, net.week), (3, 4));
        assert_eq!(net.hourly[7], 3);
        assert_eq!(net.hourly[23], 1);
        assert_eq!(net.hourly.iter().sum::<u32>(), 4, "the 10-day-old over is outside the week");
        assert_eq!(net.daily.len(), 14);
        assert_eq!(net.daily[13], DayCount { date: "2026-12-21".into(), count: 3 });
        assert_eq!(net.daily[12], DayCount { date: "2026-12-20".into(), count: 1 });
        assert_eq!(net.daily[3].count, 1, "ten days ago");
        assert_eq!(net.last_heard_unix, Some(today_0715 + 40.0));

        let quiet = &a[1];
        assert_eq!((quiet.freq.as_str(), quiet.name.as_deref(), quiet.last_heard_unix, quiet.week), ("145.500", None, None, 0));
    }

    #[test]
    fn the_same_moment_falls_on_different_days_in_different_zones() {
        // 20:00 UTC yesterday is 01:30 today in India.
        let t = NOW - 16.0 * 3600.0;
        let recs = vec![rec("145.400", &[t])];
        assert_eq!(summarize(&recs, &[], NOW, IST, 7)[0].today, 1);
        assert_eq!(summarize(&recs, &[], NOW, 0, 7)[0].today, 0);
    }

    #[test]
    fn old_frequencies_follow_the_stations_and_clips_without_a_log_count_once() {
        let mut old = rec("146.000", &[]);
        old.start_unix = NOW - 3600.0;
        let mut no_freq = rec("", &[NOW]);
        no_freq.net = Some("Net with no log".into());
        let a = summarize(&[old, no_freq], &[("145.400".into(), String::new())], NOW, 0, 14);
        assert_eq!(a.iter().map(|x| x.freq.as_str()).collect::<Vec<_>>(), vec!["145.400", "146.000"]);
        assert_eq!(a[1].today, 1);
    }
}
