/// Decimal units, matching Finder and Disk Utility.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut u = 0;
    // 999.5 would print as "1000", so step up a unit slightly early.
    while v >= 999.5 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if v < 9.995 {
        format!("{v:.2} {}", UNITS[u])
    } else if v < 99.95 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// Like [`bytes`] with an explicit sign; zero has none.
pub fn signed(n: i64) -> String {
    match n {
        0 => "0 B".into(),
        n if n > 0 => format!("+{}", bytes(n as u64)),
        n => format!("\u{2212}{}", bytes(n.unsigned_abs())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(999_900), "1.00 MB");
        assert_eq!(bytes(12_340_000_000), "12.3 GB");
        assert_eq!(bytes(99_960_000), "100 MB");
        assert_eq!(signed(-2_000_000), "\u{2212}2.00 MB");
        assert_eq!(signed(0), "0 B");
    }
}
