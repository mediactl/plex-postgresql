//! The password a connection is opened with.
//!
//! `PLEX_PG_PASSWORD` is what the process was started with, and nothing
//! outside a process can change its environment. A role whose password is
//! rotated would lock a running Plex out one connection at a time: the
//! sessions that are open stay open (PostgreSQL asks for a password when a
//! session starts and never again), and every one opened after it -- a slot
//! the idle parker closed, a reconnect after a failover, a pool that grows --
//! is refused, until Plex is restarted with the new password.
//!
//! `PLEX_PG_PASSWORD_FILE` names a file that holds the password instead: a
//! Kubernetes Secret's key, mounted, which the kubelet rewrites when the
//! Secret changes. It is read each time a connection is opened, so the next
//! connection after the file changes is made with the new password and Plex
//! is not restarted. `PLEX_PG_PASSWORD` stands while the file is not there
//! or holds nothing.
//!
//! The file and the server do not change at the same instant. Where
//! CloudNativePG sets the role's password and a kubelet rewrites the file,
//! the server is first by a minute or more (measured on a kind cluster,
//! 2026-12-30: 1 s against 86 s and 89 s): a connection opened in between
//! is refused, as one would be with no file at all, and the next one after
//! the file changes is not.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::db_interpose_conn_utils::{log_error, log_info};
use crate::env_utils;

/// Names the file the password is read from.
pub(crate) const ENV_PASSWORD_FILE: &str = "PLEX_PG_PASSWORD_FILE";

/// Whether the last read of the file failed, so its failure is said once
/// and not for every connection.
static UNREADABLE: AtomicBool = AtomicBool::new(false);

/// A mark of the password the file last held; 0 before the first read. The
/// password itself is kept nowhere.
static LAST_SEEN: AtomicU64 = AtomicU64::new(0);

/// The password to open a connection with now: what the file
/// `PLEX_PG_PASSWORD_FILE` names holds, and `started_with` (the
/// environment's `PLEX_PG_PASSWORD`) with no such variable or while the
/// file is absent or empty.
pub(crate) fn current_password(started_with: &str) -> String {
    password_at(
        env_utils::env_string(ENV_PASSWORD_FILE).as_deref(),
        started_with,
    )
}

/// `current_password` for the file the environment names, or none.
fn password_at(file: Option<&str>, started_with: &str) -> String {
    match file {
        Some(path) if !path.is_empty() => password_from(path, started_with),
        _ => started_with.to_string(),
    }
}

/// What the file at `path` holds, without the line ending a hand-written
/// file ends in, or `otherwise`. Nothing else is trimmed: a password may
/// begin or end with a space.
fn password_from(path: &str, otherwise: &str) -> String {
    let held = match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            text.trim_end_matches(['\n', '\r']).to_string()
        }
        Err(err) => {
            if !UNREADABLE.swap(true, Ordering::Relaxed) {
                log_error(&format!(
                    "{} names {}, which cannot be read ({}); using PLEX_PG_PASSWORD until it can",
                    ENV_PASSWORD_FILE, path, err
                ));
            }
            return otherwise.to_string();
        }
    };
    if UNREADABLE.swap(false, Ordering::Relaxed) {
        log_info(&format!("{} can be read again", ENV_PASSWORD_FILE));
    }
    if held.is_empty() {
        return otherwise.to_string();
    }
    let mark = mark_of(&held);
    let before = LAST_SEEN.swap(mark, Ordering::Relaxed);
    if before != 0 && before != mark {
        log_info(&format!(
            "the password in {} changed; connections are opened with the new one from here",
            ENV_PASSWORD_FILE
        ));
    }
    held
}

/// A mark that differs when the password does, and is never 0.
fn mark_of(password: &str) -> u64 {
    let mut h = DefaultHasher::new();
    password.hash(&mut h);
    h.finish() | 1
}

/// `value` as a libpq connection string takes any value: in single quotes,
/// with a backslash before each backslash and single quote in it. Written
/// bare, a value ends at its first space and a backslash in it swallows the
/// character after, which a generated password may well hold.
pub(crate) fn conninfo_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if c == '\\' || c == '\'' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::io::Write;
    use std::os::raw::{c_char, c_int};

    // No test here sets the variable: the suite's other tests read the
    // environment from their own threads while it would be changing.

    fn write(path: &std::path::Path, content: &[u8]) {
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(content).unwrap();
    }

    #[test]
    fn with_no_file_named_the_password_is_the_environments() {
        assert_eq!(password_at(None, "from-env"), "from-env");
        assert_eq!(password_at(Some(""), "from-env"), "from-env");
    }

    #[test]
    fn the_file_is_read_each_time_a_password_is_asked_for() {
        let dir = std::env::temp_dir().join(format!("plex-pg-password-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("password");
        let named = file.to_str();

        // Not there yet: a Secret made after the pod. The environment's
        // stands.
        assert_eq!(password_at(named, "started"), "started");

        write(&file, b"one");
        assert_eq!(password_at(named, "started"), "one");

        // Rotated under the running process: the next connection has it.
        write(&file, b"two\n");
        assert_eq!(password_at(named, "started"), "two");
        write(&file, b"three\r\n");
        assert_eq!(password_at(named, "started"), "three");

        // A file that holds nothing holds no password.
        write(&file, b"\n");
        assert_eq!(password_at(named, "started"), "started");

        // Only the line ending goes: a password may end in a space.
        write(&file, b" p w \n");
        assert_eq!(password_at(named, "started"), " p w ");

        std::fs::remove_file(&file).unwrap();
        assert_eq!(password_at(named, "started"), "started");
        let _ = std::fs::remove_dir(&dir);
    }

    #[repr(C)]
    struct PQconninfoOption {
        keyword: *mut c_char,
        envvar: *mut c_char,
        compiled: *mut c_char,
        val: *mut c_char,
        label: *mut c_char,
        dispchar: *mut c_char,
        dispsize: c_int,
    }

    extern "C" {
        fn PQconninfoParse(
            conninfo: *const c_char,
            errmsg: *mut *mut c_char,
        ) -> *mut PQconninfoOption;
        fn PQconninfoFree(options: *mut PQconninfoOption);
    }

    /// What libpq itself reads `keyword` as in `conninfo`; None when it
    /// refuses the string or the keyword has no value.
    fn libpq_reads(conninfo: &str, keyword: &str) -> Option<String> {
        let c = CString::new(conninfo).unwrap();
        let options = unsafe { PQconninfoParse(c.as_ptr(), std::ptr::null_mut()) };
        if options.is_null() {
            return None;
        }
        let mut found = None;
        let mut o = options;
        unsafe {
            while !(*o).keyword.is_null() {
                if CStr::from_ptr((*o).keyword).to_str() == Ok(keyword) && !(*o).val.is_null() {
                    found = Some(CStr::from_ptr((*o).val).to_string_lossy().into_owned());
                }
                o = o.add(1);
            }
            PQconninfoFree(options);
        }
        found
    }

    #[test]
    fn libpq_reads_back_the_password_it_was_given() {
        for password in [
            "plain",
            "",
            "two words",
            " leading and trailing ",
            r"back\slash",
            r"ends in a backslash\",
            "it's quoted",
            "a=b host=elsewhere",
            // External Secrets' Password generator's symbols, all of them.
            r#"~!@#$%^&*()_+`-={}|[]\:"<>?,./"#,
        ] {
            let conninfo = format!(
                "host=h port=5432 dbname=d user=u password={} connect_timeout=5",
                conninfo_value(password)
            );
            assert_eq!(
                libpq_reads(&conninfo, "password").unwrap_or_default(),
                password,
                "password {:?}",
                password
            );
            // What follows the password is still read as itself.
            assert_eq!(libpq_reads(&conninfo, "host").as_deref(), Some("h"));
            assert_eq!(
                libpq_reads(&conninfo, "connect_timeout").as_deref(),
                Some("5")
            );
        }
    }

    /// Why the value is quoted: written bare, as it was, libpq reads another
    /// password than the one given.
    #[test]
    fn a_bare_password_is_not_always_the_password() {
        let bare = |password: &str| {
            libpq_reads(
                &format!("host=h password={} connect_timeout=5", password),
                "password",
            )
        };
        assert_eq!(bare(r"back\slash").as_deref(), Some("backslash"));
        assert_eq!(bare("two words"), None, "libpq refuses the whole string");
    }

    #[test]
    fn a_mark_is_never_the_one_that_means_no_password_was_seen() {
        assert_ne!(mark_of(""), 0);
        assert_ne!(mark_of("a"), mark_of("b"));
    }
}
