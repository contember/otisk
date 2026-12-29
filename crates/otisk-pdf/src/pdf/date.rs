//! Deterministic date formatting for the PDF `/Info` dict.
//!
//! Replaces `SystemTime::now()` with a caller-supplied UNIX epoch — both
//! `CreationDate` and `ModDate` go through this function. Same algorithm
//! as `archive/phase0-spikes/spike-pdfx4/src/main.rs::epoch_to_ymdhms` (Howard Hinnant's
//! "civil from days", public domain) so the bytes match across crates.
//!
//! The PDF date syntax (PDF 1.7 §7.9.4) is `(D:YYYYMMDDHHmmSSOHH'mm')`
//! with the `O` part either `+`, `-` or `Z`. We always emit UTC →
//! `+00'00'`.

/// Format `epoch` (UNIX seconds, UTC) as a PDF date string.
///
/// Output shape: `"D:YYYYMMDDHHmmSS+00'00'"` (22 ASCII bytes). The
/// returned string is intended to be wrapped in `pdf_writer::Str(...)`
/// or `pdf_writer::TextStr(...)` for emit.
///
/// Pure function — no clock access, no environment lookup.
#[must_use]
pub fn pdf_date(epoch: i64) -> String {
    let (y, mo, d, h, mi, s) = epoch_to_ymdhms(epoch);
    format!("D:{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}+00'00'")
}

/// Build a `pdf_writer::Date` from `epoch` (UNIX seconds, UTC).
///
/// Convenience wrapper for callers that prefer the typed `Date` writer
/// over the raw string form. Both surfaces produce the same bytes.
#[must_use]
pub fn pdf_writer_date(epoch: i64) -> pdf_writer::Date {
    let (y, mo, d, h, mi, s) = epoch_to_ymdhms(epoch);
    pdf_writer::Date::new(y)
        .month(mo)
        .day(d)
        .hour(h)
        .minute(mi)
        .second(s)
        .utc_offset_hour(0)
}

/// Convert UNIX seconds (UTC, no leap seconds, valid 1970-01-01..9999)
/// to a Gregorian `(year, month, day, hour, minute, second)` tuple.
///
/// Algorithm: Howard Hinnant's "civil from days" — see
/// <https://howardhinnant.github.io/date_algorithms.html>. Released into
/// the public domain; we avoid pulling `chrono`/`time` for one call
/// site. The same routine ships in `spike-pdfx4`; keeping the code in
/// two places is fine — it's ~15 lines and never needs to change.
fn epoch_to_ymdhms(epoch: i64) -> (u16, u8, u8, u8, u8, u8) {
    let secs_per_day = 86_400_i64;
    let days = epoch.div_euclid(secs_per_day);
    let secs_in_day = epoch.rem_euclid(secs_per_day);

    // Days since civil 1970-01-01 → civil date.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp.wrapping_sub(9) }) as u8;
    let y = if m <= 2 { y + 1 } else { y };

    let h = (secs_in_day / 3600) as u8;
    let mi = ((secs_in_day % 3600) / 60) as u8;
    let s = (secs_in_day % 60) as u8;
    (y as u16, m, d, h, mi, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_zero_is_unix_origin() {
        assert_eq!(epoch_to_ymdhms(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(pdf_date(0), "D:19700101000000+00'00'");
    }

    #[test]
    fn epoch_2026_01_01_round_trip() {
        // 2026-01-01T00:00:00Z = 1767225600 seconds since epoch.
        assert_eq!(epoch_to_ymdhms(1_767_225_600), (2026, 1, 1, 0, 0, 0));
        assert_eq!(pdf_date(1_767_225_600), "D:20260101000000+00'00'");
    }

    #[test]
    fn pdf_date_string_format() {
        // 2 ("D:") + 14 (YYYYMMDDHHmmSS) + 7 ("+00'00'") = 23 bytes.
        let s = pdf_date(1_767_225_600);
        assert_eq!(s.len(), 23);
        assert!(s.starts_with("D:"));
        assert!(s.ends_with("+00'00'"));
    }
}
