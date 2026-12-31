use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::byte_utils::contains_icase_bytes;
use crate::db_interpose_common::stderr_ptr;
use crate::db_interpose_common::tls_in_resolve_tables_ptr;
use crate::db_interpose_conn_utils::cstr_prefix;
use crate::ffi_types::{sqlite3, sqlite3_stmt, PgConnection, PgStmt};
use crate::log_debug_lazy;

mod cached;
mod retry;
mod support;

pub(crate) const SQLITE_DONE: c_int = 101;
pub(crate) const SQLITE_ROW: c_int = 100;
pub(crate) const SQLITE_ERROR: c_int = 1;

pub(crate) const STEP_RESULT_FALLBACK: c_int = -1;
pub(crate) const STEP_RESULT_DONE: c_int = SQLITE_DONE;
pub(crate) const STEP_RESULT_ROW: c_int = SQLITE_ROW;
pub(crate) const STEP_RESULT_ERROR: c_int = SQLITE_ERROR;

const PQTRANS_IDLE: c_int = 0;
const LOADONE_STEP_TRACE_LIMIT: u32 = 5_000;
static LOADONE_STEP_TRACE_COUNT: AtomicU32 = AtomicU32::new(0);

use cached::step_handle_cached_stmt;
use retry::{maybe_retry_step, note_pg_conn_error};
pub(crate) use support::call_sqlite3_db_handle;
use support::{call_sqlite3_sql, orig_step, pg_exception_note_phase, shim_alloc_maybe_log};

/// Real `sqlite3_step` as the shim calls it, for other modules' tests.
#[cfg(test)]
pub(crate) unsafe fn orig_step_for_tests(p_stmt: *mut sqlite3_stmt) -> c_int {
    orig_step(p_stmt)
}

/// One step without the retries around it, and whether it reported the
/// connection as the reason it failed, for other modules' tests.
#[cfg(test)]
pub(crate) unsafe fn step_once_for_tests(p_stmt: *mut sqlite3_stmt) -> (c_int, bool) {
    let rc = my_sqlite3_step_impl(p_stmt);
    (rc, retry::take_conn_error_for_tests())
}

/// What a step refused for want of a connection leaves as the handle's error.
pub(crate) const NO_CONNECTION_MSG: &str = "plex-postgresql: no PostgreSQL connection available";

/// The step of a statement PostgreSQL answers, with no connection to run it
/// on: PostgreSQL is down, or the pool had none to give. It is refused.
///
/// The step used to carry on to real SQLite, whose file is the shadow, with
/// the tables and none of the rows: a read answered no rows as a success
/// ("step: retry succeeded"), and a write answered DONE with nothing sent.
/// The second such step of a read never returned. SQLite resets a halted
/// statement itself and steps it again (sqlite3Step, `restart_step`); that
/// reset comes through the shim's sqlite3_reset, which leaves SQLite alone
/// for a statement of PostgreSQL's (reset_pg_stmt_locked); the statement
/// stayed halted, and the loop has no other way out. Seen 2026-12-31 on the
/// suite's rig, PostgreSQL two minutes in restarting on a loaded machine:
/// Plex's HTTP thread span in `SELECT ... FROM accounts ac WHERE ac.id=:C1`
/// and the server answered nothing more, PostgreSQL back or not.
///
/// The prepare has refused since 2026-10-16 (refuse_without_pool_connection);
/// a statement Plex prepared before and kept reaches only the step. Upstream
/// refuses at the head of the step when the handle's own session is gone
/// (5573fc1, a session for each handle, which this fork does not have).
///
/// The refusal is not reported as a lost connection, so the step is not
/// tried again (maybe_retry_step): the acquire that found no connection has
/// been through the pool's own retries already, the same delays, and five
/// more of those would hold a thread of Plex's for minutes.
///
/// A write already sent and a read already at its end answer DONE, as they
/// would with a connection.
unsafe fn step_without_connection(pg_stmt: *mut PgStmt) -> c_int {
    let s = &*pg_stmt;
    let finished = {
        let _stmt_guard = PgStmt::lock_mutex(pg_stmt);
        (s.is_pg == 1 && s.write_executed != 0) || (s.is_pg == 2 && s.read_done != 0)
    };
    if finished {
        return SQLITE_DONE;
    }
    crate::db_interpose_conn_utils::log_error(&format!(
        "STEP: {} -- refusing rather than the shadow: {}",
        NO_CONNECTION_MSG,
        cstr_prefix(
            if s.pg_sql.is_null() { s.sql } else { s.pg_sql },
            200,
            "NULL"
        )
    ));
    refuse_step(pg_stmt, NO_CONNECTION_MSG);
    SQLITE_ERROR
}

/// Leave `msg` as the statement's error and as its handle's `sqlite3_errmsg`.
unsafe fn refuse_step(pg_stmt: *mut PgStmt, msg: &str) {
    let s = &*pg_stmt;
    set_stmt_translation_error(pg_stmt, msg);
    if !s.shadow_stmt.is_null() {
        let handle_conn =
            crate::pg_client::rust_pg_find_handle_connection(call_sqlite3_db_handle(s.shadow_stmt));
        if !handle_conn.is_null() {
            (&mut *handle_conn).set_last_error(SQLITE_ERROR, msg);
        }
    }
}

/// Refuse a statement of a handle whose transaction went with its
/// connection (`pg_client::txn::is_lost`): run now, it would be committed on
/// its own, outside the transaction Plex believes it is in. A statement
/// that had finished is still done.
unsafe fn step_in_lost_transaction(pg_stmt: *mut PgStmt) -> c_int {
    let s = &*pg_stmt;
    let finished = {
        let _stmt_guard = PgStmt::lock_mutex(pg_stmt);
        (s.is_pg == 1 && s.write_executed != 0) || (s.is_pg == 2 && s.read_done != 0)
    };
    if finished {
        return SQLITE_DONE;
    }
    crate::db_interpose_conn_utils::log_error(&format!(
        "STEP: {}: {}",
        crate::pg_client::txn::LOST_MSG,
        cstr_prefix(
            if s.pg_sql.is_null() { s.sql } else { s.pg_sql },
            200,
            "NULL"
        )
    ));
    refuse_step(pg_stmt, crate::pg_client::txn::LOST_MSG);
    SQLITE_ERROR
}

fn set_stmt_translation_error(pg_stmt: *mut PgStmt, msg: &str) {
    unsafe {
        if pg_stmt.is_null() {
            return;
        }
        let stmt = &mut *pg_stmt;
        if stmt.conn().is_null() {
            return;
        }
        (&mut *stmt.conn()).set_last_error(SQLITE_ERROR, msg);
    }
}

use crate::env_utils::loadone_trace_enabled;

/// Forward a registered transaction-control statement (`is_pg == 3`) to
/// PostgreSQL. None when the statement is not transaction control, or
/// forwarding is off: the caller answers DONE as for any skipped SQL.
unsafe fn step_transaction_control(pg_stmt: *mut PgStmt) -> Option<c_int> {
    let s = &*pg_stmt;
    if !crate::pg_client::txn::enabled() || s.sql.is_null() {
        return None;
    }
    let sql = crate::db_interpose_helpers::cstr_to_str_or_empty(s.sql);
    let cmd = crate::pg_client::txn::classify_sql(sql)?;
    let db = if s.shadow_stmt.is_null() {
        std::ptr::null_mut()
    } else {
        call_sqlite3_db_handle(s.shadow_stmt)
    };
    // A transaction that went with its connection is ended by Plex, not by
    // PostgreSQL, which no longer has it (pg_client::txn::is_lost).
    if let Some(answer) = crate::pg_client::txn::answer_lost(db, &cmd) {
        return Some(match answer {
            Ok(()) => SQLITE_DONE,
            Err(msg) => {
                refuse_step(pg_stmt, &msg);
                SQLITE_ERROR
            }
        });
    }
    let conn = transaction_connection(db);
    // A ROLLBACK with no connection has nothing to roll back: a transaction
    // lives on the connection its BEGIN went to, and with that gone
    // PostgreSQL has rolled it back. Refusing it left Plex, which rolls back
    // on its error path, with a second error for the same outage.
    if conn.is_null()
        && matches!(
            cmd,
            crate::pg_client::txn::TxnCmd::Rollback | crate::pg_client::txn::TxnCmd::RollbackTo(_)
        )
    {
        return Some(SQLITE_DONE);
    }
    match crate::pg_client::txn::run(conn, db, &cmd) {
        Ok(()) => Some(SQLITE_DONE),
        Err(msg) => {
            let msg = format!("PG transaction control failed: {} :: {}", sql, msg);
            set_stmt_translation_error(pg_stmt, &msg);
            if !conn.is_null() {
                (&mut *conn).set_last_error(SQLITE_ERROR, &msg);
            }
            crate::db_interpose_conn_utils::log_error(&msg);
            Some(SQLITE_ERROR)
        }
    }
}

/// The connection a transaction-control statement for `db` runs on: the
/// one its transaction is already pinned to, else the thread's own slot --
/// acquired through the pool, which skips a slot with a stream in flight,
/// so the BEGIN never lands on a connection another statement is reading.
pub(crate) unsafe fn transaction_connection(db: *mut sqlite3) -> *mut PgConnection {
    let pinned = crate::pg_client::txn::pinned_conn(db);
    if !pinned.is_null() && !(&*pinned).conn.is_null() {
        return pinned;
    }
    let found = crate::pg_client::rust_pg_find_connection(db);
    if found.is_null() {
        return std::ptr::null_mut();
    }
    let fc = &*found;
    if fc.is_pg_active != 0 && !fc.conn.is_null() {
        return found;
    }
    std::ptr::null_mut()
}

fn take_step_trace_slot() -> Option<u32> {
    if !loadone_trace_enabled() {
        return None;
    }

    let slot = LOADONE_STEP_TRACE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if slot > LOADONE_STEP_TRACE_LIMIT {
        return None;
    }
    Some(slot)
}

unsafe fn trace_step_entry(
    slot: u32,
    p_stmt: *mut sqlite3_stmt,
    db: *mut sqlite3,
    registry_hit: bool,
    cache_hit: bool,
    sql: *const c_char,
) {
    let file = crate::db_interpose_open::lookup_db_handle_filename(db);
    let file_ptr = file
        .as_ref()
        .map(|s| s.as_ptr())
        .unwrap_or(b"<untracked>\0".as_ptr() as *const c_char);
    let handle_conn = crate::pg_client::rust_pg_find_handle_connection(db);
    let trace_sql = if sql.is_null() {
        b"<null>\0".as_ptr() as *const c_char
    } else {
        sql
    };

    let _ = libc::fprintf(
        stderr_ptr(),
        b"[LOADONE_TRACE][step] seq=%u stmt=%p db=%p file=%.900s registry=%d cache=%d handle_conn=%p sql=%.900s\n\0"
            .as_ptr() as *const c_char,
        slot,
        p_stmt as *mut c_void,
        db as *mut c_void,
        file_ptr,
        registry_hit as c_int,
        cache_hit as c_int,
        handle_conn as *mut c_void,
        trace_sql,
    );
    let _ = libc::fflush(stderr_ptr());
}

unsafe fn trace_step_null_select_stmt(
    p_stmt: *mut sqlite3_stmt,
    db: *mut sqlite3,
    sql: *const c_char,
) {
    if !loadone_trace_enabled() || sql.is_null() {
        return;
    }

    let sql_bytes = CStr::from_ptr(sql).to_bytes();
    if !contains_icase_bytes(sql_bytes, b"select") {
        return;
    }

    let registry_hit = crate::pg_statement::rust_stmt_find(p_stmt as usize) != 0;
    let cache_hit = crate::pg_statement::rust_cached_stmt_find(p_stmt as usize) != 0;
    let file = crate::db_interpose_open::lookup_db_handle_filename(db);
    let file_ptr = file
        .as_ref()
        .map(|s| s.as_ptr())
        .unwrap_or(b"<untracked>\0".as_ptr() as *const c_char);
    let handle_conn = crate::pg_client::rust_pg_find_handle_connection(db);
    let _ = libc::fprintf(
        stderr_ptr(),
        b"[LOADONE_TRACE][step] null_pg_stmt stmt=%p db=%p file=%.900s registry=%d cache=%d handle_conn=%p sql=%.900s\n\0"
            .as_ptr() as *const c_char,
        p_stmt as *mut c_void,
        db as *mut c_void,
        file_ptr,
        registry_hit as c_int,
        cache_hit as c_int,
        handle_conn as *mut c_void,
        sql,
    );
    let _ = libc::fflush(stderr_ptr());
}

#[no_mangle]
pub extern "C" fn rust_my_sqlite3_step(p_stmt: *mut sqlite3_stmt) -> c_int {
    let dbg_stmt = crate::pg_statement::rust_stmt_find(p_stmt as usize) as *mut PgStmt;
    let mut dbg_sql: *const c_char = std::ptr::null();
    let dbg_db: *mut sqlite3;

    unsafe {
        if !dbg_stmt.is_null() {
            let s = &*dbg_stmt;
            dbg_sql = if !s.pg_sql.is_null() { s.pg_sql } else { s.sql };
        }
        if dbg_sql.is_null() {
            dbg_sql = call_sqlite3_sql(p_stmt);
        }
        dbg_db = call_sqlite3_db_handle(p_stmt);
        if let Some(slot) = take_step_trace_slot() {
            let cache_hit = crate::pg_statement::rust_cached_stmt_find(p_stmt as usize) != 0;
            trace_step_entry(
                slot,
                p_stmt,
                dbg_db,
                !dbg_stmt.is_null(),
                cache_hit,
                dbg_sql,
            );
        }
    }

    let phase = b"step\0";
    unsafe {
        pg_exception_note_phase(phase.as_ptr() as *const c_char, dbg_sql, p_stmt, dbg_db);
    }

    let rc = unsafe { my_sqlite3_step_impl(p_stmt) };

    let rc = match maybe_retry_step(p_stmt, rc) {
        Some(retry_rc) => retry_rc,
        None => rc,
    };
    unsafe { forget_error_after_success(dbg_stmt, rc) };
    rc
}

/// SQLite's errcode is the result of the most recent call on the handle: a
/// step that returns a row or finishes clears an earlier failure. The shim
/// kept the connection's last error until the next prepare, and Plex, which
/// reads errcode after every step on its error path, threw std::exception
/// on every request that followed one failed search (2026-10-16).
unsafe fn forget_error_after_success(pg_stmt: *mut PgStmt, rc: c_int) {
    if pg_stmt.is_null() || (rc != SQLITE_ROW && rc != SQLITE_DONE) {
        return;
    }
    let s = &*pg_stmt;
    for conn in [s.conn(), s.result_conn()] {
        if !conn.is_null() {
            (*conn).clear_last_error();
        }
    }
}

unsafe fn my_sqlite3_step_impl(p_stmt: *mut sqlite3_stmt) -> c_int {
    shim_alloc_maybe_log();

    if *tls_in_resolve_tables_ptr() != 0 {
        return orig_step(p_stmt);
    }

    let pg_stmt = crate::pg_statement::rust_stmt_find(p_stmt as usize) as *mut PgStmt;

    if !pg_stmt.is_null() {
        let s = &*pg_stmt;
        s.in_step.store(1, Ordering::SeqCst);
    }

    if !pg_stmt.is_null() {
        let s = &*pg_stmt;
        if s.is_pg != 0 && s.is_pg != 3 && s.pg_sql.is_null() {
            let msg = format!(
                "PG step missing translated SQL: {}",
                cstr_prefix(s.sql, 220, "NULL")
            );
            set_stmt_translation_error(pg_stmt, &msg);
            crate::db_interpose_conn_utils::log_error(&msg);
            return SQLITE_ERROR;
        }

        if s.is_pg == 3 {
            // Skipped SQL (PRAGMA, VACUUM, ...) is a no-op: SQLITE_DONE.
            // Transaction control is forwarded to PostgreSQL on the thread's
            // own slot, pinned to the handle until the transaction ends
            // (pg_client::txn), unless PLEX_PG_TRANSACTIONS turns that off.
            if let Some(rc) = step_transaction_control(pg_stmt) {
                return rc;
            }
            log_debug_lazy!(
                "[RACE_DEBUG] STEP_END thread={:p} stmt={:p} rc={} reason=skip",
                libc::pthread_self() as *mut c_void,
                p_stmt,
                SQLITE_DONE
            );
            return SQLITE_DONE;
        }
    }

    if pg_stmt.is_null() {
        // SQLite passthrough (fts3_tokenizer, icu_load_collation, load_extension):
        // skip all PG routing and go directly to orig_step on real SQLite.
        let step_sql = call_sqlite3_sql(p_stmt);
        if !step_sql.is_null() {
            let sql_str = std::ffi::CStr::from_ptr(step_sql).to_str().unwrap_or("");
            if crate::pg_config::is_sqlite_passthrough_str(sql_str) {
                return orig_step(p_stmt);
            }
        }
        trace_step_null_select_stmt(p_stmt, call_sqlite3_db_handle(p_stmt), step_sql);
        let cached_rc = step_handle_cached_stmt(p_stmt);
        if cached_rc != STEP_RESULT_FALLBACK {
            return cached_rc;
        }
    }

    if !pg_stmt.is_null() {
        let s = &*pg_stmt;
        if (s.is_pg == 1 || s.is_pg == 2)
            && !s.shadow_stmt.is_null()
            && crate::pg_client::txn::is_lost(call_sqlite3_db_handle(s.shadow_stmt))
        {
            return step_in_lost_transaction(pg_stmt);
        }
    }

    let mut exec_conn: *mut PgConnection = std::ptr::null_mut();

    if !pg_stmt.is_null() {
        let s = &*pg_stmt;
        // A statement that is mid-stream stays on the connection it is
        // streaming from. Asking the pool here handed its own second step a
        // different connection, which read as the statement crossing threads
        // and ran the query again from the first row; see
        // streaming_conn_for_this_thread.
        exec_conn = crate::db_interpose_step_read_utils::streaming_conn_for_this_thread(pg_stmt);
        if exec_conn.is_null() && !s.shadow_stmt.is_null() {
            let db = call_sqlite3_db_handle(s.shadow_stmt);
            // Inside a transaction every statement of the handle runs on the
            // connection the BEGIN went to.
            let pinned = crate::pg_client::txn::pinned_conn(db);
            if !pinned.is_null() && !(&*pinned).conn.is_null() {
                exec_conn = pinned;
                crate::pg_client::rust_pool_touch_connection(exec_conn as *const c_void);
            }
            let handle_conn = if exec_conn.is_null() {
                crate::pg_client::rust_pg_find_connection(db)
            } else {
                std::ptr::null_mut()
            };
            if !handle_conn.is_null() {
                let hc = &*handle_conn;
                if hc.is_pg_active != 0
                    && crate::db_interpose_helpers::rust_is_library_or_blobs_db_path(
                        hc.db_path.as_ptr(),
                    ) != 0
                {
                    if !hc.conn.is_null() {
                        exec_conn = handle_conn;
                    } else {
                        let thread_conn =
                            crate::pg_client::rust_pool_get_connection(hc.db_path.as_ptr())
                                as *mut PgConnection;
                        if !thread_conn.is_null() {
                            let tc = &*thread_conn;
                            if tc.is_pg_active != 0 && !tc.conn.is_null() {
                                exec_conn = thread_conn;
                                crate::pg_client::rust_pool_touch_connection(
                                    exec_conn as *const c_void,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // What PostgreSQL answers is never stepped in SQLite, connection or not.
    if !pg_stmt.is_null() {
        let s = &*pg_stmt;
        let connected = !exec_conn.is_null() && !(&*exec_conn).conn.is_null();
        if (s.is_pg == 1 || s.is_pg == 2) && !connected {
            return step_without_connection(pg_stmt);
        }
    }

    if !pg_stmt.is_null() && !exec_conn.is_null() {
        let s = &*pg_stmt;
        if !s.pg_sql.is_null() && !(&*exec_conn).conn.is_null() {
            let (param_values, stmt_is_pg, read_done, has_cached_result, write_executed, pg_sql) = {
                let _stmt_guard = PgStmt::lock_mutex(pg_stmt);
                let max_params = s.param_count.max(0) as usize;
                let max_params = max_params.min(s.param_values.len());
                let mut pv: Vec<*const c_char> = vec![std::ptr::null(); max_params];
                for i in 0..max_params {
                    pv[i] = s.param_values[i] as *const c_char;
                }
                (
                    pv,
                    s.is_pg,
                    s.read_done != 0,
                    !s.cached_result.is_null(),
                    s.write_executed != 0,
                    s.pg_sql,
                )
            };

            if stmt_is_pg == 2 {
                if read_done {
                    return SQLITE_DONE;
                }

                if has_cached_result {
                    return crate::db_interpose_step_read_utils::rust_step_read_advance_cached_result(
                        pg_stmt,
                    );
                }

                crate::db_interpose_step_read_utils::rust_step_read_log_debug_context(
                    pg_stmt, exec_conn,
                );
                crate::db_interpose_step_read_utils::rust_step_read_prepare_reexecution_state(
                    pg_stmt, exec_conn,
                );

                let (read_done, has_cached_result, streaming_mode, has_result) = {
                    let _stmt_guard = PgStmt::lock_mutex(pg_stmt);
                    (
                        s.read_done != 0,
                        !s.cached_result.is_null(),
                        s.streaming_mode != 0,
                        !s.result.is_null(),
                    )
                };

                if read_done {
                    return SQLITE_DONE;
                }

                if has_cached_result {
                    return crate::db_interpose_step_read_utils::rust_step_read_advance_cached_result(
                        pg_stmt,
                    );
                }

                if streaming_mode {
                    return crate::db_interpose_step_read_utils::rust_step_read_streaming_next(
                        p_stmt, pg_stmt,
                    );
                }

                if has_result {
                    return crate::db_interpose_step_read_utils::rust_step_read_eager_next(pg_stmt);
                }

                let mut conn_error = 0;
                let first_rc = crate::db_interpose_step_read_utils::rust_step_read_first_execute(
                    pg_stmt,
                    &mut exec_conn,
                    param_values.as_ptr(),
                    &mut conn_error,
                );
                if first_rc == STEP_RESULT_ERROR && conn_error != 0 {
                    note_pg_conn_error();
                }
                return first_rc;
            } else if stmt_is_pg == 1 {
                if write_executed {
                    return SQLITE_DONE;
                }

                // Legacy txn terminator check — with current classification, txn control
                // is is_pg=3 (step returns DONE earlier), so this should never trigger.
                // Kept as defense-in-depth; can be removed in a future cleanup.
                let mut txn_state = PQTRANS_IDLE;
                if crate::db_interpose_step_write_utils::rust_step_pg_write_should_noop(
                    exec_conn,
                    pg_sql,
                    &mut txn_state,
                ) != 0
                {
                    log_debug_lazy!(
                        "TXN_NOOP: skipping tx terminator in state={} sql={}",
                        txn_state,
                        cstr_prefix(pg_sql, 120, "(null)")
                    );
                    let _stmt_guard = PgStmt::lock_mutex(pg_stmt);
                    let s_mut = &mut *pg_stmt;
                    s_mut.write_executed = 1;
                    return SQLITE_DONE;
                }

                crate::db_interpose_step_write_utils::rust_step_write_log_debug_context(
                    pg_stmt,
                    exec_conn,
                    param_values.as_ptr(),
                );

                if crate::db_interpose_step_write_utils::rust_step_write_should_skip_special_insert(
                    pg_stmt,
                    exec_conn,
                    param_values.as_ptr(),
                ) != 0
                {
                    return SQLITE_DONE;
                }

                let mut prep_conn_error = 0;
                let prep_rc =
                    crate::db_interpose_step_write_utils::rust_step_write_prepare_connection(
                        pg_stmt,
                        &mut exec_conn,
                        &mut prep_conn_error,
                    );
                if prep_rc == STEP_RESULT_ERROR {
                    if prep_conn_error != 0 {
                        note_pg_conn_error();
                    }
                    return SQLITE_ERROR;
                }

                let mut write_conn_error = 0;
                let write_rc =
                    crate::db_interpose_step_write_utils::rust_step_write_execute_and_finalize(
                        pg_stmt,
                        exec_conn,
                        param_values.as_ptr(),
                        &mut write_conn_error,
                    );
                if write_rc == STEP_RESULT_ERROR {
                    if write_conn_error != 0 {
                        note_pg_conn_error();
                    }
                    return SQLITE_ERROR;
                }
                // A RETURNING write of Plex's own answers its row first
                // (write_exec::plex_reads_returning_rows); the next step is
                // DONE through write_executed.
                if write_rc == STEP_RESULT_ROW {
                    return SQLITE_ROW;
                }
            }
        }
    }

    if !pg_stmt.is_null() {
        let s = &*pg_stmt;
        if s.is_pg != 0 {
            if s.is_pg == 1 {
                return SQLITE_DONE;
            }
            crate::db_interpose_step_write_utils::rust_step_log_step_exit_trace(pg_stmt);
        }
    }

    let rc = orig_step(p_stmt);
    if rc != SQLITE_ROW && rc != SQLITE_DONE {
        let db = call_sqlite3_db_handle(p_stmt);
        let errmsg = if db.is_null() {
            b"no db handle\0".as_ptr() as *const c_char
        } else {
            crate::db_interpose_metadata::rust_my_sqlite3_errmsg(db)
        };
        let sql = call_sqlite3_sql(p_stmt);
        libc::fprintf(
            stderr_ptr(),
            b"[SQLITE_STEP_ERROR] rc=%d errmsg='%s' sql='%.900s'\n\0".as_ptr() as *const c_char,
            rc,
            errmsg,
            if sql.is_null() {
                b"<null>\0".as_ptr() as *const c_char
            } else {
                sql
            },
        );
        libc::fflush(stderr_ptr());
    }
    rc
}
