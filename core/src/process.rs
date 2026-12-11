//! Facts about the running process.

/// Resident set size in KB, from `/proc/self/status`.
///
/// Linux and Android only, and `None` elsewhere rather than a fabricated zero.
pub fn rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}
