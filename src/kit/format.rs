use super::{Locale, GB, MB};

/// Format a floating-point number with explicit locale separators:
/// Portuguese (`1.234,5`) or English (`1,234.5`).
pub fn fmt_num(v: f64, decimals: usize, locale: Locale) -> String {
    let (group, point) = match locale {
        Locale::English => (',', '.'),
        Locale::Portuguese => ('.', ','),
    };
    let s = format!("{:.*}", decimals, v);
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s.as_str(), None),
    };
    let (sign, unsigned) = match int.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", int),
    };
    let mut out = String::with_capacity(s.len() + 4);
    out.push_str(sign);
    let digits: Vec<char> = unsigned.chars().collect();
    for (i, c) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(group);
        }
        out.push(*c);
    }
    if let Some(f) = frac {
        out.push(point);
        out.push_str(f);
    }
    out
}

// Linux reports KiB and these functions use powers of 1024 throughout.
const LARGE: &str = if cfg!(target_os = "linux") {
    "GiB"
} else {
    "GB"
};
const SMALL: &str = if cfg!(target_os = "linux") {
    "MiB"
} else {
    "MB"
};

pub fn fmt_bytes(b: u64, locale: Locale) -> String {
    #[cfg(target_os = "linux")]
    if b > 0 && b < MB / 10 {
        return if b >= 1024 {
            format!("{} KiB", fmt_num(b as f64 / 1024.0, 1, locale))
        } else {
            format!("{b} B")
        };
    }
    if b >= GB {
        format!("{} {LARGE}", fmt_num(b as f64 / GB as f64, 2, locale))
    } else {
        format!("{} {SMALL}", fmt_num(b as f64 / MB as f64, 1, locale))
    }
}

pub fn fmt_bytes_short(b: u64, locale: Locale) -> String {
    if b >= GB {
        format!("{} {LARGE}", fmt_num(b as f64 / GB as f64, 1, locale))
    } else {
        format!("{} {SMALL}", fmt_num(b as f64 / MB as f64, 0, locale))
    }
}

pub fn fmt_gb(b: u64, locale: Locale) -> String {
    format!("{} {LARGE}", fmt_num(b as f64 / GB as f64, 1, locale))
}

/// Variable-precision percentage: one decimal below 10%, integer at or above 10%.
pub fn fmt_pct(p: f32, locale: Locale) -> String {
    let decimals = if p < 10.0 { 1 } else { 0 };
    format!("{}%", fmt_num(p as f64, decimals, locale))
}

pub fn fmt_bps(bps: f64, locale: Locale) -> String {
    if !bps.is_finite() || bps < 0.0 {
        return "—".into();
    }
    let b = bps as u64;
    if b >= GB {
        format!("{} GB/s", fmt_num(b as f64 / GB as f64, 2, locale))
    } else if b >= MB {
        format!("{} MB/s", fmt_num(b as f64 / MB as f64, 1, locale))
    } else {
        format!("{} KB/s", fmt_num(b as f64 / 1024.0, 0, locale))
    }
}

pub fn fmt_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}min", secs / 60)
    } else if secs < 86400 {
        format!("{}h {}min", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d {}h", secs / 86400, (secs % 86400) / 3600)
    }
}
