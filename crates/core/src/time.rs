use anyhow::{Result, bail};

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Half-open range of unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub from: i64,
    pub to: i64,
}

impl Range {
    pub fn last(secs: i64) -> Self {
        let to = now();
        Self { from: to - secs, to }
    }
    pub fn len(&self) -> i64 {
        (self.to - self.from).max(1)
    }
    pub fn is_empty(&self) -> bool {
        self.to <= self.from
    }
}

/// Parses "90s", "30m", "24h", "7d" or "2w".
pub fn parse_duration(s: &str) -> Result<i64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let Ok(n) = n.parse::<i64>() else {
        bail!("expected a duration such as 30m, 24h or 7d, got \"{s}\"");
    };
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "w" => 7 * 86400,
        _ => bail!("expected a duration such as 30m, 24h or 7d, got \"{s}\""),
    };
    match n.checked_mul(mult) {
        Some(v) if v <= 366 * 86400 => Ok(v),
        _ => bail!("\"{s}\" is too long; history goes back 30 days"),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Local {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub weekday: u32,
    pub offset: i64,
}

pub fn local(ts: i64) -> Local {
    // SAFETY: localtime_r only writes to the tm we pass in; zeroed tm is valid.
    unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        Local {
            year: tm.tm_year + 1900,
            month: tm.tm_mon as u32,
            day: tm.tm_mday as u32,
            hour: tm.tm_hour as u32,
            min: tm.tm_min as u32,
            weekday: tm.tm_wday as u32,
            offset: tm.tm_gmtoff as i64,
        }
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn clock(ts: i64) -> String {
    let l = local(ts);
    format!("{:02}:{:02}", l.hour, l.min)
}
pub fn date(ts: i64) -> String {
    let l = local(ts);
    format!("{} {}", MONTHS[l.month as usize % 12], l.day)
}
pub fn date_clock(ts: i64) -> String {
    format!("{} {}", date(ts), clock(ts))
}
/// "Dec 21 14:00 – 16:00", repeating the date only when it changes.
pub fn span(r: Range) -> String {
    if date(r.from) == date(r.to) {
        format!("{} – {}", date_clock(r.from), clock(r.to))
    } else {
        format!("{} – {}", date_clock(r.from), date_clock(r.to))
    }
}
pub fn ago(secs: i64) -> String {
    match secs {
        ..5 => "just now".into(),
        5..120 => format!("{secs}s ago"),
        120..7200 => format!("{}m ago", secs / 60),
        7200..172_800 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durations() {
        assert_eq!(parse_duration("24h").unwrap(), 86400);
        assert_eq!(parse_duration(" 7d ").unwrap(), 604800);
        for bad in ["", "h", "10", "5x", "-3h", "99999999999999d"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }
}
