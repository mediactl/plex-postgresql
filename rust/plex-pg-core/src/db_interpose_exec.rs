use crate::byte_utils::{contains_bytes, contains_icase_bytes, starts_with_icase_bytes};
mod pg_path;
mod support;

use crate::db_interpose_common::stderr_ptr;
use crate::db_interpose_conn_utils::{
    apply_pg_session_settings, connect_new, cstr_prefix, cstr_to_string_or, log_error, log_info,
    PgConnConfig, PthreadMutexGuard,
};
use crate::ffi_types::sqlite3;
use crate::libpq_helpers::PGresult;
use pg_path::exec_via_postgres;
use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use support::orig_exec;

/// Real `sqlite3_exec` as the shim calls it, for other modules' tests.
#[cfg(test)]
pub(crate) fn orig_exec_for_tests(
    db: *mut sqlite3,
    sql: *const c_char,
    callback: ExecCallback,
    arg: *mut c_void,
    errmsg: *mut *mut c_char,
) -> c_int {
    orig_exec(db, sql, callback, arg, errmsg)
}

const SQLITE_OK: c_int = 0;
const SQLITE_ERROR: c_int = 1;
const SQLITE_ABORT: c_int = 4;

const CONNECTION_OK: c_int = 0;
const PGRES_COMMAND_OK: c_int = 1;
const PGRES_TUPLES_OK: c_int = 2;
const PG_DIAG_SQLSTATE: c_int = b'C' as c_int;

const PG_RETRY_MAX_DELAYS: usize = 10;

pub(crate) type ExecCallback =
    Option<unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>;

thread_local! {
    static EXEC_RETRY_COUNT: Cell<i32> = const { Cell::new(0) };
    static EXEC_PG_CONN_ERROR: Cell<i32> = const { Cell::new(0) };
}

#[repr(C)]
struct SqlTranslation {
    sql: *mut c_char,
    param_names: *mut *mut c_char,
    param_count: c_int,
    success: c_int,
    error: [c_char; 256],
}

extern "C" {
    static mut orig_sqlite3_exec: Option<
        unsafe extern "C" fn(
            *mut sqlite3,
            *const c_char,
            ExecCallback,
            *mut c_void,
            *mut *mut c_char,
        ) -> c_int,
    >;

    fn rewrite_blobs_schema_migrations(sql: *const c_char, db_path: *const c_char) -> *mut c_char;
    fn pg_config_get() -> *mut PgConnConfig;
    fn sql_translate(sql: *const c_char) -> SqlTranslation;
    fn sql_translation_free(result: *mut SqlTranslation);
}

use crate::env_utils::loadone_trace_enabled;

fn trim_ascii_sql(bytes: &[u8]) -> &[u8] {
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
        i += 1;
    }
    &bytes[i..]
}

unsafe fn trace_exec_skipped_select(
    route: *const c_char,
    db: *mut sqlite3,
    pg_conn: *mut crate::ffi_types::PgConnection,
    sql: *const c_char,
) {
    if !loadone_trace_enabled() || sql.is_null() {
        return;
    }

    let sql_bytes = trim_ascii_sql(CStr::from_ptr(sql).to_bytes());
    if !starts_with_icase_bytes(sql_bytes, b"select") {
        return;
    }

    let file = crate::db_interpose_open::lookup_db_handle_filename(db);
    let file_ptr = file
        .as_ref()
        .map(|s| s.as_ptr())
        .unwrap_or(b"<untracked>\0".as_ptr() as *const c_char);
    let handle_conn = crate::pg_client::rust_pg_find_handle_connection(db);
    let _ = libc::fprintf(
        stderr_ptr(),
        b"[LOADONE_TRACE][exec] route=%s db=%p file=%.900s handle_conn=%p pg_conn=%p sql=%.900s\n\0"
            .as_ptr() as *const c_char,
        route,
        db as *mut c_void,
        file_ptr,
        handle_conn as *mut c_void,
        pg_conn as *mut c_void,
        sql,
    );
    let _ = libc::fflush(stderr_ptr());
}

#[no_mangle]
pub extern "C" fn rust_my_sqlite3_exec(
    db: *mut sqlite3,
    sql: *const c_char,
    callback: ExecCallback,
    arg: *mut c_void,
    errmsg: *mut *mut c_char,
) -> c_int {
    let rc = rust_my_sqlite3_exec_impl(db, sql, callback, arg, errmsg);

    let mut delays = [0i32; PG_RETRY_MAX_DELAYS];
    let mut max_retries = 0i32;
    crate::pg_config::pg_config_get_retry_delays(delays.as_mut_ptr(), &mut max_retries);

    let retry_count = EXEC_RETRY_COUNT.with(|c| c.get());
    let conn_error = EXEC_PG_CONN_ERROR.with(|c| c.get());

    if rc == SQLITE_ERROR && retry_count < max_retries && conn_error != 0 {
        EXEC_PG_CONN_ERROR.with(|c| c.set(0));
        let delay = delays[retry_count as usize];
        let new_count = retry_count + 1;
        EXEC_RETRY_COUNT.with(|c| c.set(new_count));
        log_error(&format!(
            "exec: PG conn error, retry {}/{} in {}ms (thread {:p})",
            new_count,
            max_retries,
            delay,
            unsafe { libc::pthread_self() } as *mut c_void
        ));

        let delay_ms = if delay < 0 { 0 } else { delay as u32 };
        unsafe {
            libc::usleep(delay_ms.saturating_mul(1000));
        }

        EXEC_PG_CONN_ERROR.with(|c| c.set(0));
        let retry_rc = rust_my_sqlite3_exec(db, sql, callback, arg, errmsg);

        if new_count > 0 && retry_rc != SQLITE_ERROR {
            log_error(&format!(
                "exec: retry succeeded after {} attempt(s)",
                new_count
            ));
        }
        EXEC_RETRY_COUNT.with(|c| c.set(0));
        return retry_rc;
    }

    if retry_count > 0 {
        if rc == SQLITE_ERROR {
            log_error("exec: retries exhausted, returning SQLITE_ERROR");
        }
        EXEC_RETRY_COUNT.with(|c| c.set(0));
    }

    rc
}

/// Answer an exec on a PostgreSQL-backed handle that has no connection,
/// rather than run it on the shadow SQLite. None when the shadow is where
/// the SQL belongs, or the handle is SQLite's own.
///
/// Until 2026-12-31 the exec carried on as for a SQLite handle, as the
/// prepare did before `refuse_without_pool_connection`: a write ran on the
/// shadow and was lost, a `BEGIN` or a `COMMIT` was answered there as if
/// PostgreSQL had heard it.
///
/// - Passthrough SQL (the engine's own configuration, `sqlite_master`) and
///   skipped SQL (PRAGMA, VACUUM) run on the shadow, as with a connection.
/// - A `ROLLBACK` is SQLITE_OK and reaches nothing: a transaction lives on
///   the connection its BEGIN went to, and with that gone PostgreSQL has
///   rolled it back. The shadow never held one.
/// - Anything else is SQLITE_ERROR with an errmsg.
///
/// With `PLEX_PG_TRANSACTIONS=0` transaction control is skipped SQL.
unsafe fn refuse_without_connection(
    db: *mut sqlite3,
    sql: *const c_char,
    errmsg: *mut *mut c_char,
) -> Option<c_int> {
    use crate::pg_client::txn::{self, TxnCmd};

    if !crate::pg_client::handle_is_pg_backed(db) {
        return None;
    }
    let sql_str = crate::db_interpose_helpers::cstr_to_str_or_empty(sql);
    if crate::pg_config::is_sqlite_passthrough_str(sql_str) {
        return None;
    }
    let control = if txn::enabled() {
        txn::classify_sql(sql_str)
    } else {
        None
    };
    match control {
        Some(TxnCmd::Rollback) | Some(TxnCmd::RollbackTo(_)) => return Some(SQLITE_OK),
        Some(_) => {}
        None => {
            if crate::pg_config::pg_config_should_skip_sql(sql) != 0 {
                return None;
            }
        }
    }
    let msg = crate::db_interpose_step::NO_CONNECTION_MSG;
    log_error(&format!(
        "EXEC: {} -- refusing rather than the shadow: {}",
        msg,
        cstr_prefix(sql, 200, "NULL")
    ));
    let handle_conn = crate::pg_client::rust_pg_find_handle_connection(db);
    if !handle_conn.is_null() {
        (&mut *handle_conn).set_last_error(SQLITE_ERROR, msg);
    }
    pg_path::set_errmsg_out(errmsg, msg);
    Some(SQLITE_ERROR)
}

/// Answer an exec on a handle whose transaction went with its connection
/// (`pg_client::txn::is_lost`), without sending it: the transaction's own
/// control statements as `answer_lost` says, anything else PostgreSQL would
/// answer as an error. None when the handle has lost no transaction, or the
/// SQL is the shadow's.
pub(crate) unsafe fn refuse_in_lost_transaction(
    db: *mut sqlite3,
    sql: *const c_char,
    errmsg: *mut *mut c_char,
) -> Option<c_int> {
    use crate::pg_client::txn;

    if !txn::is_lost(db) {
        return None;
    }
    let sql_str = crate::db_interpose_helpers::cstr_to_str_or_empty(sql);
    if crate::pg_config::is_sqlite_passthrough_str(sql_str) {
        return None;
    }
    let answer = match txn::classify_sql(sql_str) {
        Some(cmd) => txn::answer_lost(db, &cmd)?,
        None if crate::pg_config::pg_config_should_skip_sql(sql) != 0 => return None,
        None => Err(txn::LOST_MSG.to_string()),
    };
    Some(match answer {
        Ok(()) => SQLITE_OK,
        Err(msg) => {
            log_error(&format!("EXEC: {}: {}", msg, cstr_prefix(sql, 200, "NULL")));
            let handle_conn = crate::pg_client::rust_pg_find_handle_connection(db);
            if !handle_conn.is_null() {
                (&mut *handle_conn).set_last_error(SQLITE_ERROR, &msg);
            }
            pg_path::set_errmsg_out(errmsg, &msg);
            SQLITE_ERROR
        }
    })
}

fn rust_my_sqlite3_exec_impl(
    db: *mut sqlite3,
    sql: *const c_char,
    callback: ExecCallback,
    arg: *mut c_void,
    errmsg: *mut *mut c_char,
) -> c_int {
    if sql.is_null() {
        log_error("exec called with NULL SQL");
        return orig_exec(db, sql, callback, arg, errmsg);
    }

    if let Some(rc) = unsafe { refuse_in_lost_transaction(db, sql, errmsg) } {
        return rc;
    }

    // Inside a transaction the handle's statements all go to the connection
    // the BEGIN went to; otherwise the thread's own slot.
    let mut pg_conn = crate::pg_client::txn::pinned_conn(db);
    if pg_conn.is_null() {
        pg_conn = crate::pg_client::rust_pg_find_connection(db);
    }

    if !pg_conn.is_null() && unsafe { (&*pg_conn).is_pg_active } != 0 {
        // SQLite engine config (fts3_tokenizer, icu_load_collation, load_extension)
        // must execute on real SQLite, not PG.
        let sql_str = unsafe { CStr::from_ptr(sql).to_str().unwrap_or("") };
        if crate::pg_config::is_sqlite_passthrough_str(sql_str) {
            unsafe {
                trace_exec_skipped_select(
                    b"sqlite_passthrough\0".as_ptr() as *const c_char,
                    db,
                    pg_conn,
                    sql,
                );
            }
            return orig_exec(db, sql, callback, arg, errmsg);
        }

        unsafe {
            trace_exec_skipped_select(b"pg_route\0".as_ptr() as *const c_char, db, pg_conn, sql);
        }
        return exec_via_postgres(pg_conn, db, sql, callback, arg, errmsg);
    }

    if let Some(rc) = unsafe { refuse_without_connection(db, sql, errmsg) } {
        return rc;
    }

    // For non-PG databases (e.g. :memory:), icu_load_collation may fail because
    // the ICU extension isn't available in the Docker runtime environment.
    // Rewrite to "SELECT NULL" so SOCI's loadOne gets a valid row instead of crashing.
    let sql_str = unsafe { CStr::from_ptr(sql).to_str().unwrap_or("") };
    let trimmed_lower = sql_str.trim().to_ascii_lowercase();
    if trimmed_lower.starts_with("select icu_load_collation")
        || trimmed_lower.starts_with("icu_load_collation")
    {
        return orig_exec(db, c"SELECT NULL".as_ptr(), callback, arg, errmsg);
    }

    let mut cleaned_sql: *mut c_char = std::ptr::null_mut();
    let mut exec_sql = sql;
    let sql_bytes = unsafe { CStr::from_ptr(sql).to_bytes() };
    if contains_icase_bytes(sql_bytes, b"collate icu_root") {
        cleaned_sql = crate::db_interpose_helpers::rust_strip_collate_icu_root(sql);
        if !cleaned_sql.is_null() {
            exec_sql = cleaned_sql;
        }
    }

    unsafe {
        trace_exec_skipped_select(
            b"sqlite_orig\0".as_ptr() as *const c_char,
            db,
            pg_conn,
            exec_sql,
        );
    }
    let rc = orig_exec(db, exec_sql, callback, arg, errmsg);
    if !cleaned_sql.is_null() {
        crate::db_interpose_helpers::rust_free_cstring(cleaned_sql);
    }
    rc
}

#[cfg(test)]
mod tests {
    use super::support::parse_positive_returning_rowid;
    use std::ffi::CString;

    #[test]
    fn parse_positive_returning_rowid_accepts_positive_values() {
        let value = CString::new("12345").unwrap();
        assert_eq!(parse_positive_returning_rowid(value.as_ptr()), Some(12345));
    }

    #[test]
    fn parse_positive_returning_rowid_rejects_null_and_empty_values() {
        let empty = CString::new("").unwrap();
        assert_eq!(parse_positive_returning_rowid(std::ptr::null()), None);
        assert_eq!(parse_positive_returning_rowid(empty.as_ptr()), None);
    }

    #[test]
    fn parse_positive_returning_rowid_rejects_zero_and_negative_values() {
        let zero = CString::new("0").unwrap();
        let negative = CString::new("-9").unwrap();
        assert_eq!(parse_positive_returning_rowid(zero.as_ptr()), None);
        assert_eq!(parse_positive_returning_rowid(negative.as_ptr()), None);
    }

    /// An exec on a handle PostgreSQL answers, with no connection to be had,
    /// ran on the shadow SQLite: the write was lost, and a BEGIN or a COMMIT
    /// was answered there as if PostgreSQL had heard it.
    #[test]
    fn an_exec_with_no_connection_is_refused_and_not_run_on_the_shadow() {
        use crate::ffi_types::{conn_ref, conn_unref, sqlite3, PgConnection};
        use std::ffi::CStr;

        let _guard = crate::test_utils::env_lock().lock().unwrap();
        let prev = std::env::var("PLEX_PG_TRANSACTIONS").ok();
        std::env::remove_var("PLEX_PG_TRANSACTIONS");
        crate::pg_client::txn::reset_enabled_for_tests();

        let handle =
            unsafe { libc::calloc(1, std::mem::size_of::<PgConnection>()) as *mut PgConnection };
        conn_ref(handle);
        let db = 0x7b5e_0003usize as *mut sqlite3;
        unsafe {
            let h = &mut *handle;
            for (i, b) in b"/x/com.plexapp.plugins.library.db".iter().enumerate() {
                h.db_path[i] = *b as std::os::raw::c_char;
            }
            h.is_pg_active = 1;
            h.shadow_db = db;
        }
        crate::pg_client::rust_pg_register_connection(handle);
        let answer = |sql: &str| {
            let sql = CString::new(sql).unwrap();
            unsafe { super::refuse_without_connection(db, sql.as_ptr(), std::ptr::null_mut()) }
        };

        for sql in [
            "UPDATE metadata_items SET title = 'x' WHERE id = 1",
            "SELECT count(*) FROM metadata_items",
            "BEGIN",
            "BEGIN IMMEDIATE",
            "COMMIT",
            "SAVEPOINT a",
            "CREATE TABLE t (id integer)",
        ] {
            assert_eq!(answer(sql), Some(super::SQLITE_ERROR), "{sql}");
        }
        unsafe {
            let h = &*handle;
            assert_eq!(h.last_error_code, super::SQLITE_ERROR);
            assert_eq!(
                CStr::from_ptr(h.last_error.as_ptr()).to_str().unwrap(),
                crate::db_interpose_step::NO_CONNECTION_MSG
            );
        }
        // Nothing is open without the connection it was opened on.
        for sql in ["ROLLBACK", "rollback transaction", "ROLLBACK TO a"] {
            assert_eq!(answer(sql), Some(super::SQLITE_OK), "{sql}");
        }
        // What belongs to the shadow still goes there.
        for sql in ["PRAGMA foreign_keys", "SELECT name FROM sqlite_master"] {
            assert_eq!(answer(sql), None, "{sql}");
        }
        // And a handle that is SQLite's own is left alone.
        crate::pg_client::rust_pg_unregister_connection(handle);
        assert_eq!(
            answer("UPDATE metadata_items SET title = 'x' WHERE id = 1"),
            None
        );
        assert!(conn_unref(handle));

        if let Some(v) = prev {
            std::env::set_var("PLEX_PG_TRANSACTIONS", v);
        }
        crate::pg_client::txn::reset_enabled_for_tests();
    }

    /// An exec on a handle whose transaction went with its connection is
    /// answered without being sent: a write is an error, the COMMIT is an
    /// error and the end of it, and what belongs to the shadow goes there.
    #[test]
    fn an_exec_in_a_lost_transaction_is_refused_until_plex_ends_it() {
        use crate::ffi_types::{sqlite3, PgConnection};
        use crate::pg_client::txn;

        let db = 0x7b5e_0004usize as *mut sqlite3;
        let conn =
            unsafe { libc::calloc(1, std::mem::size_of::<PgConnection>()) as *mut PgConnection };
        unsafe { (*conn).is_pg_active = 1 };
        let answer = |sql: &str| {
            let sql = CString::new(sql).unwrap();
            unsafe { super::refuse_in_lost_transaction(db, sql.as_ptr(), std::ptr::null_mut()) }
        };
        assert_eq!(
            answer("DELETE FROM metadata_items WHERE id = 1"),
            None,
            "none lost"
        );

        txn::open_for_tests(conn, db);
        txn::forget_connection(conn);
        assert_eq!(
            answer("DELETE FROM metadata_items WHERE id = 1"),
            Some(super::SQLITE_ERROR)
        );
        assert_eq!(
            answer("SELECT count(*) FROM metadata_items"),
            Some(super::SQLITE_ERROR)
        );
        assert_eq!(answer("PRAGMA foreign_keys"), None);
        assert_eq!(answer("SELECT name FROM sqlite_master"), None);
        assert!(txn::is_lost(db));
        assert_eq!(answer("COMMIT"), Some(super::SQLITE_ERROR));
        assert!(!txn::is_lost(db));
        assert_eq!(answer("DELETE FROM metadata_items WHERE id = 1"), None);

        txn::open_for_tests(conn, db);
        txn::forget_connection(conn);
        assert_eq!(answer("ROLLBACK"), Some(super::SQLITE_OK));
        assert!(!txn::is_lost(db));
        unsafe { libc::free(conn as *mut libc::c_void) };
    }

    /// A held guide write through sqlite3_exec is SQLITE_OK, reports the row
    /// it lists, never reaches the test's connection (no PostgreSQL behind
    /// it), and gives its callback no row.
    #[test]
    fn a_held_guide_exec_is_ok_and_never_sent() {
        use crate::guide_writer::tests::{scratch, DIR, GUIDE};
        use crate::guide_writer::{test_connection, with_writer_file, FIRST_HELD_ROWID};
        use std::os::raw::{c_char, c_int, c_void};

        unsafe extern "C" fn count_rows(
            arg: *mut c_void,
            _: c_int,
            _: *mut *mut c_char,
            _: *mut *mut c_char,
        ) -> c_int {
            *(arg as *mut u32) += 1;
            0
        }

        let path = scratch("exec");
        let conn = test_connection(&format!("{DIR}/{GUIDE}"));
        let sql = CString::new("INSERT INTO taggings (tag_id) VALUES (5) RETURNING id").unwrap();
        let mut rows = 0u32;
        with_writer_file(Some(&path), || unsafe {
            (*conn).last_changes = 2;
            let rc = super::pg_path::exec_via_postgres(
                conn,
                std::ptr::null_mut(),
                sql.as_ptr(),
                Some(count_rows),
                &mut rows as *mut u32 as *mut c_void,
                std::ptr::null_mut(),
            );
            assert_eq!(rc, super::SQLITE_OK);
            assert_eq!(rows, 0);
            assert_eq!((*conn).last_changes, 1, "the row the INSERT lists");
            let rowid = (*conn).last_insert_rowid;
            assert!(rowid > 0 && rowid <= FIRST_HELD_ROWID, "synthetic: {rowid}");
        });
        unsafe { libc::free(conn as *mut c_void) };
    }
}
