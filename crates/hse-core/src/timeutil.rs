//! 时间工具：不引入 chrono，用民用历法算法从 Unix 秒推导 UTC 日期。

use std::time::{SystemTime, UNIX_EPOCH};

/// 当前 UTC 时间的 ISO8601 字符串（秒精度），如 2026-12-14T09:21:07Z
pub fn now_iso8601() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil_from_unix(secs as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Howard Hinnant 的 civil_from_days 算法（公有领域）。
fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let h = (rem / 3600) as u32;
    let mi = ((rem % 3600) / 60) as u32;
    let s = (rem % 60) as u32;

    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, h, mi, s)
}

/// SRT 时间戳: HH:MM:SS,mmm（FR-M6-01）。负值钳为 0，小时可超 24。
pub fn srt_timestamp(seconds: f64) -> String {
    let total_ms = if seconds.is_finite() && seconds > 0.0 { (seconds * 1000.0).round() as u64 } else { 0 };
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    let s = total_s % 60;
    let m = (total_s / 60) % 60;
    let h = total_s / 3600;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_format() {
        assert_eq!(srt_timestamp(0.0), "00:00:00,000");
        assert_eq!(srt_timestamp(3661.5), "01:01:01,500");
        assert_eq!(srt_timestamp(-1.0), "00:00:00,000");
        assert_eq!(srt_timestamp(f64::NAN), "00:00:00,000");
    }

    #[test]
    fn civil_known_dates() {
        // 2000-01-01T00:00:00Z = 946684800
        assert_eq!(civil_from_unix(946684800), (2000, 1, 1, 0, 0, 0));
        // 1970-01-01T00:00:00Z = 0
        assert_eq!(civil_from_unix(0), (1970, 1, 1, 0, 0, 0));
        // 2024-02-29T12:34:56Z = 1709210096（闰年边界）
        assert_eq!(civil_from_unix(1709210096), (2024, 2, 29, 12, 34, 56));
    }
}
