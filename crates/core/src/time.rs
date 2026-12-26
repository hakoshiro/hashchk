//! 記録日時（UTC）と、処理時間の文字列を作る。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `2026-12-25T09:48Z` の形にする。
pub fn format_utc(unix_seconds: u64) -> String {
    let days = (unix_seconds / 86_400) as i64;
    let secs = unix_seconds % 86_400;
    // 1970-01-01 からの日数を暦に直す（400年周期で計算する方法）。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}Z", secs / 3_600, secs % 3_600 / 60)
}

pub fn now_utc() -> String {
    format_utc(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// 大きさを読みやすくする。
pub fn size(bytes: u64) -> String {
    const MIB: f64 = (1u64 << 20) as f64;
    match bytes as f64 {
        b if b >= 1024.0 * MIB => format!("{:.2} GiB", b / (1024.0 * MIB)),
        b if b >= 0.1 * MIB => format!("{:.1} MiB", b / MIB),
        b if b >= 1024.0 => format!("{:.1} KiB", b / 1024.0),
        _ => format!("{bytes} B"),
    }
}

/// 読んだ大きさ、かかった時間、速度。1 MB は100万バイト。
pub fn measured(bytes: u64, elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    let mut s = format!("{}、{secs:.3}秒", size(bytes));
    // 小さすぎる量や短すぎる時間から求めた速度は、当てにならない。
    if bytes >= 1 << 20 && secs >= 0.001 {
        s += &format!("、{:.0} MB/秒", bytes as f64 / secs / 1e6);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_text() {
        let ms = Duration::from_millis;
        assert_eq!(measured(3 << 30, ms(1500)), "3.00 GiB、1.500秒、2147 MB/秒");
        assert_eq!(measured(200 << 20, ms(250)), "200.0 MiB、0.250秒、839 MB/秒");
        assert_eq!(measured(2, ms(0)), "2 B、0.000秒");
        assert_eq!(measured(4096, ms(12)), "4.0 KiB、0.012秒");
        assert_eq!(measured(0, ms(12)), "0 B、0.012秒");
    }

    #[test]
    fn known_dates() {
        assert_eq!(format_utc(0), "1970-01-01T00:00Z");
        assert_eq!(format_utc(951_782_399), "2000-02-28T23:59Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00Z");
        assert_eq!(format_utc(1_798_192_080), "2026-12-25T09:48Z");
        assert_eq!(format_utc(4_102_444_800), "2100-01-01T00:00Z");
    }
}
