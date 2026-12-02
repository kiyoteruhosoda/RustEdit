//! What the file system says about a file, read once and kept as text-ready
//! values so drawing never touches the disk.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One file's facts, as read when the properties were asked for.
#[derive(Clone, Debug)]
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    /// The account that owns the file, when the system names one.
    pub owner: Option<String>,
    /// Attribute names, such as "Read-only" or "Hidden". Empty when none is set.
    pub attributes: Vec<&'static str>,
    /// Unix permission bits as `ls -l` shows them, such as `rw-r--r--`.
    pub permissions: Option<String>,
}

impl FileInfo {
    /// Read `path`'s metadata. The error is the system's message.
    pub fn read(path: &Path) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        Ok(Self {
            path: path.to_path_buf(),
            size: meta.len(),
            created: meta.created().ok(),
            modified: meta.modified().ok(),
            accessed: meta.accessed().ok(),
            owner: owner(path, &meta),
            attributes: attributes(&meta),
            permissions: permissions(&meta),
        })
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    pub fn folder(&self) -> String {
        self.path
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    }
}

/// "1,234,567 bytes (1.2 MB)"; small sizes in bytes only.
pub fn format_size(bytes: u64) -> String {
    let exact = format!("{} bytes", desk_ui::theme::format_count(bytes));
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return exact;
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{exact} ({value:.1} {})", UNITS[unit])
}

/// "2026-12-02 14:05:33 (UTC+09:00)" in the computer's time zone, which the
/// text always names. Falls back to UTC where the zone cannot be read.
pub fn format_time(at: SystemTime) -> String {
    let utc = time::OffsetDateTime::from(at);
    let offset = time::UtcOffset::local_offset_at(utc).unwrap_or(time::UtcOffset::UTC);
    format_time_at(at, offset)
}

pub fn format_time_at(at: SystemTime, offset: time::UtcOffset) -> String {
    let t = time::OffsetDateTime::from(at).to_offset(offset);
    let (h, m, _) = offset.as_hms();
    let sign = if offset.is_negative() { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} (UTC{sign}{:02}:{:02})",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        h.unsigned_abs(),
        m.unsigned_abs(),
    )
}

#[cfg(windows)]
fn attributes(meta: &std::fs::Metadata) -> Vec<&'static str> {
    use std::os::windows::fs::MetadataExt;
    const NAMES: [(u32, &str); 11] = [
        (0x1, "Read-only"),
        (0x2, "Hidden"),
        (0x4, "System"),
        (0x20, "Archive"),
        (0x100, "Temporary"),
        (0x200, "Sparse"),
        (0x400, "Link (reparse point)"),
        (0x800, "Compressed"),
        (0x1000, "Offline"),
        (0x2000, "Not indexed"),
        (0x4000, "Encrypted"),
    ];
    let bits = meta.file_attributes();
    NAMES
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, name)| *name)
        .collect()
}

#[cfg(not(windows))]
fn attributes(meta: &std::fs::Metadata) -> Vec<&'static str> {
    if meta.permissions().readonly() {
        vec!["Read-only"]
    } else {
        Vec::new()
    }
}

#[cfg(unix)]
fn permissions(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    let mut text = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 0o7;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    Some(text)
}

#[cfg(not(unix))]
fn permissions(_meta: &std::fs::Metadata) -> Option<String> {
    None
}

/// The owner's account, as `DOMAIN\name`.
#[cfg(windows)]
fn owner(path: &Path, _meta: &std::fs::Metadata) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows::Win32::Security::{
        LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SID_NAME_USE,
    };
    use windows::core::{PCWSTR, PWSTR};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut sid = PSID(std::ptr::null_mut());
    let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
    // SAFETY: `wide` is NUL-terminated and outlives the call; the out
    // pointers are valid locals.
    let status = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut sid),
            None,
            None,
            None,
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let mut name = [0u16; 256];
    let mut domain = [0u16; 256];
    let mut name_len = name.len() as u32;
    let mut domain_len = domain.len() as u32;
    let mut usage = SID_NAME_USE(0);
    // SAFETY: `sid` points into `descriptor`, freed only after this call;
    // the buffers and their lengths match.
    let found = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            PWSTR(name.as_mut_ptr()),
            &mut name_len,
            PWSTR(domain.as_mut_ptr()),
            &mut domain_len,
            &mut usage,
        )
    };
    // SAFETY: the descriptor was allocated by GetNamedSecurityInfoW for us.
    unsafe {
        LocalFree(HLOCAL(descriptor.0));
    }
    found.ok()?;
    let name = String::from_utf16_lossy(&name[..name_len as usize]);
    let domain = String::from_utf16_lossy(&domain[..domain_len as usize]);
    Some(if domain.is_empty() {
        name
    } else {
        format!("{domain}\\{name}")
    })
}

/// The owner's user name from /etc/passwd, with the numeric id.
#[cfg(unix)]
fn owner(_path: &Path, meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let uid = meta.uid();
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let name = passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let id: u32 = fields.nth(1)?.parse().ok()?;
        (id == uid).then(|| name.to_string())
    });
    Some(match name {
        Some(name) => format!("{name} ({uid})"),
        None => uid.to_string(),
    })
}

#[cfg(not(any(windows, unix)))]
fn owner(_path: &Path, _meta: &std::fs::Metadata) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn sizes_show_bytes_and_a_rounded_unit() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1023), "1,023 bytes");
        assert_eq!(format_size(1536), "1,536 bytes (1.5 KB)");
        assert_eq!(format_size(5 * 1024 * 1024), "5,242,880 bytes (5.0 MB)");
    }

    #[test]
    fn times_name_their_offset() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_764_651_933); // 2025-12-02 05:05:33 UTC
        let tokyo = time::UtcOffset::from_hms(9, 0, 0).unwrap();
        assert_eq!(format_time_at(at, tokyo), "2025-12-02 14:05:33 (UTC+09:00)");
        let west = time::UtcOffset::from_hms(-3, -30, 0).unwrap();
        assert_eq!(format_time_at(at, west), "2025-12-02 01:35:33 (UTC-03:30)");
    }

    #[test]
    fn reading_a_file_gives_its_size_place_and_times() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.txt");
        std::fs::write(&path, "hello").unwrap();
        let info = FileInfo::read(&path).unwrap();
        assert_eq!(info.size, 5);
        assert_eq!(info.name(), "note.txt");
        assert_eq!(info.folder(), dir.path().display().to_string());
        assert!(info.modified.is_some());
        assert!(info.owner.is_some(), "the owner should be named");
    }

    #[test]
    fn a_read_only_file_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixed.txt");
        std::fs::write(&path, "x").unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();
        let info = FileInfo::read(&path).unwrap();
        assert!(
            info.attributes.contains(&"Read-only"),
            "{:?}",
            info.attributes
        );
        // Let the temp dir clean up.
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(FileInfo::read(&dir.path().join("gone.txt")).is_err());
    }
}
