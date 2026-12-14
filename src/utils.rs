use std::path::{Path, PathBuf};

/// Strips Windows extended-length path prefixes (\\?\, \??\, UNC variants).
pub fn clean_path_str(s: &str) -> String {
    let trimmed = s.trim();
    if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix(r"\??\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_string()
    } else if let Some(rest) = trimmed.strip_prefix(r"\??\") {
        rest.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Cleans a path by stripping Windows extended-length path prefixes on Windows.
/// On Unix platforms, returns the path unchanged without lossy UTF-8 conversion.
pub fn clean_path<P: AsRef<Path>>(p: P) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.as_ref().to_string_lossy();
        PathBuf::from(clean_path_str(&s))
    }
    #[cfg(not(windows))]
    {
        p.as_ref().to_path_buf()
    }
}

/// Removes surrounding single or double quotes from a string.
pub fn strip_quotes(s: &str) -> String {
    let trimmed = s.trim();
    if ((trimmed.starts_with('"') && trimmed.ends_with('"'))
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
        && trimmed.len() >= 2
    {
        return trimmed[1..trimmed.len() - 1].trim().to_string();
    }
    trimmed.to_string()
}

/// Safely resolves a torrent's payload path relative to `base_dir`.
/// Prevents path traversal (e.g. `..`, absolute paths, root components),
/// rejects targeting `base_dir` itself, and protects the `.torrent` metadata dir.
pub fn safe_payload_path(base_dir: &Path, name: &str) -> Option<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }

    let rel_path = Path::new(trimmed);
    let mut normal_components = Vec::new();
    for component in rel_path.components() {
        match component {
            std::path::Component::Prefix(_)
            | std::path::Component::RootDir
            | std::path::Component::ParentDir => return None,
            std::path::Component::Normal(c) => normal_components.push(c),
            std::path::Component::CurDir => {}
        }
    }

    if normal_components.is_empty()
        || normal_components[0].to_string_lossy().eq_ignore_ascii_case(".torrent")
    {
        return None;
    }

    let target = base_dir.join(rel_path);
    let clean_target = clean_path(&target);
    let clean_base = clean_path(base_dir);

    // Target must NOT be the base download directory itself
    if clean_target == clean_base {
        return None;
    }

    // Target must start with base_dir
    if !clean_target.starts_with(&clean_base) {
        return None;
    }

    Some(clean_target)
}

/// Returns true if the input starts with a `magnet:` URI scheme (case-insensitive).
pub fn is_magnet_uri(s: &str) -> bool {
    s.trim_start()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:"))
}

/// Validates and normalizes an aria2 rate limit string (e.g. "0", "500K", "10M", "1024").
/// Empty input is normalized to "0".
pub fn validate_rate_limit(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed == "0" {
        return Ok("0".to_string());
    }
    let last = trimmed.chars().last().unwrap();
    let (digits, suffix) = if matches!(last, 'k' | 'K' | 'm' | 'M') {
        (&trimmed[..trimmed.len() - 1], Some(last.to_ascii_uppercase()))
    } else {
        (trimmed, None)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "Invalid speed limit '{}'. Use 0 or a positive integer with optional K/M suffix (e.g. 500K, 2M).",
            trimmed
        ));
    }
    Ok(match suffix {
        Some(s) => format!("{}{}", digits, s),
        None => digits.to_string(),
    })
}

/// Validates a non-negative floating-point setting (e.g. seed-ratio or seed-time).
/// Empty input is normalized to `default_val`.
pub fn validate_non_negative_number(input: &str, default_val: &str, field_name: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(default_val.to_string());
    }
    match trimmed.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(trimmed.to_string()),
        _ => Err(format!(
            "Invalid {} '{}'. Enter a non-negative number (e.g. 0, 1.0, 60).",
            field_name, trimmed
        )),
    }
}

/// Sanitizes filename characters forbidden on Windows (`:*?"<>|`) the same way aria2c does.
pub fn sanitize_windows_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if (c as u32) < 0x20 => '_',
            _ => c,
        })
        .collect()
}

/// Parses a comma-separated tag string into a clean, deduplicated vector of lowercased tags.
pub fn parse_tag_string(tags_str: &str) -> Vec<String> {
    let mut result = Vec::new();
    for tag in tags_str
        .split(',')
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
    {
        if !result.contains(&tag) {
            result.push(tag);
        }
    }
    result
}

/// Decodes a 32-character RFC 4648 Base32 string into 20 raw bytes (160-bit SHA-1 hash).
fn decode_base32_sha1(input: &str) -> Option<[u8; 20]> {
    if input.len() != 32 {
        return None;
    }
    let mut out = [0u8; 20];
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;
    let mut out_idx = 0;

    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | (val as u32);
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            if out_idx < 20 {
                out[out_idx] = ((buffer >> bits_left) & 0xFF) as u8;
                out_idx += 1;
            }
        }
    }

    if out_idx == 20 { Some(out) } else { None }
}

/// Extracts a BitTorrent v1 info-hash (40-hex or 32-char Base32 decoded to 40-char hex)
/// from a magnet URI (case-insensitive prefix matching).
pub fn extract_hash_from_magnet(magnet: &str) -> Option<String> {
    let lower = magnet.to_ascii_lowercase();
    if let Some(pos) = lower.find("urn:btih:") {
        let rest = &magnet[pos + 9..];
        let hash = rest.split(['&', '#', ' ']).next().unwrap_or(rest).trim();
        if hash.len() == 40 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_string());
        }
        if hash.len() == 32 {
            if let Some(bytes) = decode_base32_sha1(hash) {
                return Some(hex::encode(bytes));
            }
        }
    }
    None
}

/// Formats a byte count as a human-readable string (B / KB / MB / GB / TB).
pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    const TB: u64 = GB * 1024;

    if bytes >= TB {
        format!("{:.2} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

/// Formats a bytes-per-second speed as a human-readable string.
pub fn format_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        "0 B/s".to_string()
    } else {
        format!("{}/s", format_bytes(bytes_per_sec))
    }
}

/// Formats an optional ETA in seconds as a human-readable string.
pub fn format_eta(seconds: Option<u64>) -> String {
    match seconds {
        None => "∞".to_string(),
        Some(0) => "0s".to_string(),
        Some(s) => {
            let hours = s / 3600;
            let minutes = (s % 3600) / 60;
            let secs = s % 60;

            if hours > 0 {
                format!("{}h {:02}m", hours, minutes)
            } else if minutes > 0 {
                format!("{}m {:02}s", minutes, secs)
            } else {
                format!("{}s", secs)
            }
        }
    }
}

/// Checks if a process with the given PID is currently alive on the system.
#[cfg(windows)]
pub fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // ERROR_ACCESS_DENIED = 5: process exists but belongs to different security context
            return GetLastError() == 5;
        }

        let mut exit_code: u32 = 0;
        let res = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);

        res != 0 && exit_code == STILL_ACTIVE as u32
    }
}

/// Attempts to terminate a process by PID.
#[cfg(windows)]
pub fn terminate_process(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    if pid == 0 || pid == std::process::id() {
        return;
    }

    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            let _ = TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

#[cfg(unix)]
pub fn is_process_alive(pid: u32) -> bool {
    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid_t <= 0 {
        return false;
    }
    unsafe {
        if libc::kill(pid_t, 0) == 0 {
            true
        } else {
            std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
}

#[cfg(unix)]
pub fn terminate_process(pid: u32) {
    let Ok(pid_t) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pid_t <= 0 || pid == std::process::id() {
        return;
    }
    unsafe {
        let _ = libc::kill(pid_t, libc::SIGTERM);
    }
}

#[cfg(not(any(windows, unix)))]
pub fn is_process_alive(_pid: u32) -> bool {
    true
}

#[cfg(not(any(windows, unix)))]
pub fn terminate_process(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_quotes() {
        assert_eq!(strip_quotes("\"hello world\""), "hello world");
        assert_eq!(strip_quotes("'hello world'"), "hello world");
        assert_eq!(
            strip_quotes("  \"C:\\Path With Spaces\\file.torrent\"  "),
            "C:\\Path With Spaces\\file.torrent"
        );
        assert_eq!(strip_quotes("no_quotes.torrent"), "no_quotes.torrent");
        assert_eq!(strip_quotes("\"\""), "");
        assert_eq!(strip_quotes("''"), "");
    }

    #[test]
    fn test_clean_path_str() {
        assert_eq!(
            clean_path_str(r"\\?\C:\Users\mark\Downloads"),
            r"C:\Users\mark\Downloads"
        );
        assert_eq!(
            clean_path_str(r"\\?\UNC\server\share\file.torrent"),
            r"\\server\share\file.torrent"
        );
        assert_eq!(clean_path_str(r"\??\D:\torrents"), r"D:\torrents");
        assert_eq!(clean_path_str(r"\??\UNC\server\share"), r"\\server\share");
        assert_eq!(
            clean_path_str(r"K:\_my\code\grav-aria2-tui"),
            r"K:\_my\code\grav-aria2-tui"
        );
        assert_eq!(clean_path_str("/tmp/torrents"), "/tmp/torrents");
    }

    #[test]
    fn test_extract_hash_from_magnet() {
        let uri = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Ubuntu";
        assert_eq!(
            extract_hash_from_magnet(uri),
            Some("0123456789abcdef0123456789abcdef01234567".to_string())
        );

        let uri2 =
            "magnet:?dn=Test&xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567&tr=http://tracker";
        assert_eq!(
            extract_hash_from_magnet(uri2),
            Some("0123456789ABCDEF0123456789ABCDEF01234567".to_string())
        );

        assert_eq!(extract_hash_from_magnet("https://example.com/file.torrent"), None);
    }

    #[test]
    fn test_format_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KB");
        assert_eq!(format_bytes(1_048_576), "1.00 MB");
        assert_eq!(format_bytes(1_073_741_824), "1.00 GB");
        assert_eq!(format_bytes(1_099_511_627_776), "1.00 TB");
    }

    #[test]
    fn test_format_speed() {
        assert_eq!(format_speed(0), "0 B/s");
        assert_eq!(format_speed(1_048_576), "1.00 MB/s");
    }

    #[test]
    fn test_format_eta() {
        assert_eq!(format_eta(None), "∞");
        assert_eq!(format_eta(Some(0)), "0s");
        assert_eq!(format_eta(Some(45)), "45s");
        assert_eq!(format_eta(Some(125)), "2m 05s");
        assert_eq!(format_eta(Some(3665)), "1h 01m");
    }

    #[test]
    fn test_safe_payload_path() {
        let base = Path::new("C:\\Downloads");
        assert_eq!(
            safe_payload_path(base, "ubuntu.iso"),
            Some(PathBuf::from("C:\\Downloads\\ubuntu.iso"))
        );
        assert_eq!(
            safe_payload_path(base, "folder/file.mkv"),
            Some(PathBuf::from("C:\\Downloads\\folder\\file.mkv"))
        );
        // Rejections
        assert_eq!(safe_payload_path(base, ""), None);
        assert_eq!(safe_payload_path(base, "   "), None);
        assert_eq!(safe_payload_path(base, "."), None);
        assert_eq!(safe_payload_path(base, ".."), None);
        assert_eq!(safe_payload_path(base, "../escape"), None);
        assert_eq!(safe_payload_path(base, "..\\escape"), None);
        assert_eq!(safe_payload_path(base, "C:\\Other\\file"), None);
        assert_eq!(safe_payload_path(base, "/etc/passwd"), None);
    }

    #[test]
    fn test_parse_tag_string() {
        assert_eq!(
            parse_tag_string("linux, ISO, distro , "),
            vec!["linux".to_string(), "iso".to_string(), "distro".to_string()]
        );
        assert!(parse_tag_string("   ").is_empty());
    }

    #[test]
    fn test_is_process_alive() {
        // Current process must be alive
        assert!(is_process_alive(std::process::id()));
        // PID 0 and u32::MAX (which would wrap to -1 on Unix) are not valid process targets
        assert!(!is_process_alive(0));
        assert!(!is_process_alive(u32::MAX));
        // Absurd PID that cannot exist
        assert!(!is_process_alive(99_999_999));
    }

    #[test]
    fn test_is_magnet_uri_and_validators() {
        assert!(is_magnet_uri("magnet:?xt=urn:btih:1234"));
        assert!(is_magnet_uri("  MAGNET:?xt=urn:btih:1234"));
        assert!(!is_magnet_uri("https://example.com/a.torrent"));
        assert!(!is_magnet_uri(""));

        assert_eq!(validate_rate_limit(""), Ok("0".to_string()));
        assert_eq!(validate_rate_limit("0"), Ok("0".to_string()));
        assert_eq!(validate_rate_limit("500k"), Ok("500K".to_string()));
        assert_eq!(validate_rate_limit("2M"), Ok("2M".to_string()));
        assert_eq!(validate_rate_limit("1024"), Ok("1024".to_string()));
        assert!(validate_rate_limit("500kb").is_err());
        assert!(validate_rate_limit("-10K").is_err());
        assert!(validate_rate_limit("K").is_err());

        assert_eq!(
            validate_non_negative_number("1.5", "1.0", "seed ratio"),
            Ok("1.5".to_string())
        );
        assert_eq!(
            validate_non_negative_number("", "0", "seed time"),
            Ok("0".to_string())
        );
        assert!(validate_non_negative_number("-1", "0", "seed time").is_err());
        assert!(validate_non_negative_number("abc", "1.0", "seed ratio").is_err());
    }
}
