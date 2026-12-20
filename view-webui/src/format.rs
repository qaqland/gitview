pub fn human_size(size: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let size = size as f64;
    if size >= MIB {
        format_unit(size / MIB, "MiB")
    } else if size >= KIB {
        format_unit(size / KIB, "KiB")
    } else {
        format!("{} B", size as u64)
    }
}

fn format_unit(value: f64, unit: &str) -> String {
    let formatted = format!("{value:.1}");
    let number = formatted.strip_suffix(".0").unwrap_or(&formatted);
    format!("{number} {unit}")
}

pub fn utc_time(unix_seconds: i64) -> String {
    utc_stamp(unix_seconds, "[year]-[month]-[day] [hour]:[minute] UTC")
}

/// Same timestamp without the zone label, for columns headed "Time (UTC)".
pub fn utc_time_without_zone(unix_seconds: i64) -> String {
    utc_stamp(unix_seconds, "[year]-[month]-[day] [hour]:[minute]")
}

fn utc_stamp(unix_seconds: i64, format: &'static str) -> String {
    let format =
        time::format_description::parse_borrowed::<2>(format).expect("static format description");
    time::OffsetDateTime::from_unix_timestamp(unix_seconds)
        .map(|date| date.to_offset(time::UtcOffset::UTC).format(&format))
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| "Unknown date".to_string())
}
