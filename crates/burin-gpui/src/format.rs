//! Number formatting shared by the views (same rules as `src/format.ts`).

/// Decimal units, like Etcher (and drive vendors).
pub fn bytes(value: Option<f64>) -> String {
    let Some(mut v) = value else { return "Unknown size".into() };
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if v >= 100.0 || i == 0 { format!("{} {}", v.round(), UNITS[i]) } else { format!("{v:.1} {}", UNITS[i]) }
}

pub fn size(value: Option<u64>) -> String {
    bytes(value.map(|v| v as f64))
}

pub fn duration(seconds: f64) -> String {
    if !seconds.is_finite() {
        return String::new();
    }
    let s = seconds.max(0.0).round() as u64;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_the_web_ui() {
        assert_eq!(bytes(None), "Unknown size");
        assert_eq!(bytes(Some(512.0)), "512 B");
        assert_eq!(bytes(Some(31_914_983_424.0)), "31.9 GB");
        assert_eq!(bytes(Some(256_060_514_304.0)), "256 GB");
        assert_eq!(duration(59.4), "59s");
        assert_eq!(duration(125.0), "2m 5s");
        assert_eq!(duration(3_725.0), "1h 2m");
    }
}
