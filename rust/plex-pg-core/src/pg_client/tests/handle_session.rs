//! A blobs or guide handle owns its one PostgreSQL connection, and a
//! session it has lost is made again at the next lookup
//! (`revive_handle_session`). Until 2026-12-31 nothing made it again: after
//! an outage longer than one statement's retries the handle answered from
//! the shadow SQLite, an empty guide, until Plex was restarted.
//!
//! No PostgreSQL is behind these: `NEXT_HANDLE_SESSION` says what the next
//! connect comes to, and a `Ready` carries a pointer that is never handed to
//! libpq. The loss itself -- libpq finding the connection bad, the reset and
//! the fresh connect failing -- is the end-to-end suite's
//! (`resilience.postgres-outage`).

use super::*;
use crate::ffi_types::{conn_ref, conn_unref, sqlite3, PgConnection};
use crate::guide_writer::tests::{DIR, GUIDE};
use crate::libpq_helpers::PGconn;
use crate::pg_client::connection_lifecycle::{
    expire_revive_wait_for_tests, reset_revive_for_tests, HandleSession, HANDLE_SESSION_ATTEMPTS,
    NEXT_HANDLE_SESSION,
};

const BLOBS: &str = "/x/com.plexapp.plugins.library.blobs.db";

fn guide() -> String {
    format!("{DIR}/{GUIDE}")
}

/// A registered handle on `path` with a session, as the open leaves one.
fn handle(path: &str, db: usize) -> *mut PgConnection {
    let c = unsafe { libc::calloc(1, std::mem::size_of::<PgConnection>()) as *mut PgConnection };
    assert!(!c.is_null());
    conn_ref(c);
    unsafe {
        write_str_to_cbuf(&mut (*c).db_path, path);
        (*c).is_pg_active = 1;
        (*c).shadow_db = db as *mut sqlite3;
    }
    crate::pg_client::rust_pg_register_connection(c);
    c
}

/// What the step and exec paths leave when they find the connection bad and
/// neither `PQreset` nor a fresh connect brings it back: closed, and marked
/// not active (`ensure_connection_ready`, `exec_via_postgres`).
fn lose_session(h: *mut PgConnection) {
    unsafe {
        (*h).conn = std::ptr::null_mut();
        (*h).is_pg_active = 0;
    }
}

fn next_connect(answer: HandleSession) {
    NEXT_HANDLE_SESSION.with(|next| next.borrow_mut().push_back(answer));
}

fn attempts() -> usize {
    HANDLE_SESSION_ATTEMPTS.with(|n| n.get())
}

fn lookup(db: usize) -> *mut PgConnection {
    crate::pg_client::rust_pg_find_connection(db as *const sqlite3)
}

fn release(h: *mut PgConnection) {
    // The session a test "made" is a number, not libpq's.
    unsafe { (*h).conn = std::ptr::null_mut() };
    NEXT_HANDLE_SESSION
        .with(|next| assert!(next.borrow().is_empty(), "an answer nobody asked for"));
    crate::pg_client::rust_pg_unregister_connection(h);
    assert!(conn_unref(h));
}

#[test]
fn a_lost_session_is_made_again_at_the_next_lookup() {
    for (path, db) in [
        (guide(), 0x6e5e_0001usize),
        (BLOBS.to_string(), 0x6e5e_0002),
    ] {
        reset_revive_for_tests();
        let h = handle(&path, db);
        assert_eq!(lookup(db), h, "{path}: with a session, the handle's own");
        assert_eq!(attempts(), 0, "{path}: and nothing is connected for it");

        lose_session(h);
        let session = 0x5e55_1000usize as *mut PGconn;
        next_connect(HandleSession::Ready(session));
        assert_eq!(lookup(db), h, "{path}: PostgreSQL is back");
        assert_eq!(attempts(), 1);
        unsafe {
            assert_eq!((*h).conn, session);
            assert_eq!((*h).is_pg_active, 1);
        }
        assert_eq!(lookup(db), h);
        assert_eq!(attempts(), 1, "{path}: made once");
        release(h);
    }
}

#[test]
fn a_session_that_cannot_be_made_is_tried_again_after_a_wait() {
    reset_revive_for_tests();
    let db = 0x6e5e_0003usize;
    let h = handle(&guide(), db);
    lose_session(h);

    next_connect(HandleSession::Unreachable(
        "could not translate host name".into(),
    ));
    assert!(lookup(db).is_null(), "PostgreSQL is away: no connection");
    assert_eq!(attempts(), 1);
    // A request prepares and steps many statements; they do not each pay
    // for a connect.
    for _ in 0..5 {
        assert!(lookup(db).is_null());
    }
    assert_eq!(attempts(), 1, "held off until the wait is over");

    expire_revive_wait_for_tests();
    next_connect(HandleSession::Unreachable("connection refused".into()));
    assert!(lookup(db).is_null());
    assert_eq!(attempts(), 2);

    expire_revive_wait_for_tests();
    let session = 0x5e55_2000usize as *mut PGconn;
    next_connect(HandleSession::Ready(session));
    assert_eq!(lookup(db), h, "and made when PostgreSQL answers");
    assert_eq!(attempts(), 3);
    release(h);
}

/// Without a session the handle is still PostgreSQL's: its statements are
/// refused, not sent to the shadow, and the refusal is what `errmsg` reads.
#[test]
fn a_handle_without_a_session_is_not_sqlites() {
    reset_revive_for_tests();
    for (path, db) in [
        (guide(), 0x6e5e_0004usize),
        (BLOBS.to_string(), 0x6e5e_0005),
    ] {
        let h = handle(&path, db);
        lose_session(h);
        assert!(
            crate::pg_client::handle_is_pg_backed(db as *const sqlite3),
            "{path}"
        );
        assert_eq!(
            crate::pg_client::peek_connection(db as *const sqlite3),
            h,
            "{path}"
        );
        assert_eq!(attempts(), 0, "neither of them connects");
        release(h);
    }
}

/// A guide's handle opened while PostgreSQL was away was registered without
/// the look for its schema the open makes. A guide nobody has made a schema
/// for is the SQLite file it is.
#[test]
fn a_guide_with_no_schema_stays_sqlite_once_postgresql_answers() {
    reset_revive_for_tests();
    let db = 0x6e5e_0006usize;
    let h = handle(&guide(), db);
    lose_session(h);

    next_connect(HandleSession::NoSchema);
    assert!(lookup(db).is_null());
    assert_eq!(attempts(), 1);
    assert!(!crate::pg_client::handle_is_pg_backed(db as *const sqlite3));
    assert!(crate::pg_client::peek_connection(db as *const sqlite3).is_null());
    assert!(lookup(db).is_null());
    assert_eq!(attempts(), 1, "and is not asked about again");
    release(h);
}

/// Through `sqlite3_exec` itself: with no session to be had the write is an
/// error with the reason on the handle, where it used to run on the shadow
/// and be lost, and a ROLLBACK is done.
#[test]
fn an_exec_on_a_guide_without_a_session_never_reaches_the_shadow() {
    let _env = crate::test_utils::env_lock().lock().unwrap();
    let prev = std::env::var("PLEX_PG_TRANSACTIONS").ok();
    std::env::remove_var("PLEX_PG_TRANSACTIONS");
    crate::pg_client::txn::reset_enabled_for_tests();
    reset_revive_for_tests();

    let db = 0x6e5e_0007usize;
    let h = handle(&guide(), db);
    lose_session(h);
    next_connect(HandleSession::Unreachable("connection refused".into()));
    let exec = |sql: &str| {
        let sql = c(sql);
        crate::db_interpose_exec::rust_my_sqlite3_exec(
            db as *mut sqlite3,
            sql.as_ptr(),
            None,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(exec("DELETE FROM metadata_items WHERE id = 1"), 1);
    unsafe {
        assert_eq!(
            std::ffi::CStr::from_ptr((*h).last_error.as_ptr())
                .to_str()
                .unwrap(),
            crate::db_interpose_step::NO_CONNECTION_MSG
        );
    }
    assert_eq!(exec("ROLLBACK"), 0);
    assert_eq!(attempts(), 1);
    release(h);

    if let Some(v) = prev {
        std::env::set_var("PLEX_PG_TRANSACTIONS", v);
    }
    crate::pg_client::txn::reset_enabled_for_tests();
}

/// A stream whose connection was closed between two rows ended as if the
/// rows had: Plex read a cut-off list as the whole.
#[test]
fn a_stream_whose_connection_went_is_an_error_not_the_end_of_the_rows() {
    let conn = unsafe { libc::calloc(1, std::mem::size_of::<PgConnection>()) as *mut PgConnection };
    conn_ref(conn);
    let sql = c("SELECT id FROM media_items");
    let stmt = crate::pg_statement::rust_stmt_create(
        std::ptr::null_mut(),
        sql.as_ptr(),
        std::ptr::null_mut(),
    );
    unsafe {
        let s = &mut *stmt;
        s.is_pg = 2;
        s.pg_sql = libc::strdup(sql.as_ptr());
        s.streaming_mode = 1;
        s.set_streaming_conn(conn);
        (*conn).streaming_active.store(1, Ordering::Relaxed);
    }
    let rc = crate::db_interpose_step_read_utils::rust_step_read_streaming_next(
        std::ptr::null_mut(),
        stmt,
    );
    assert_eq!(rc, 1, "SQLITE_ERROR, not SQLITE_DONE");
    unsafe {
        assert_eq!((*conn).last_error_code, 1);
        assert_eq!((*conn).streaming_active.load(Ordering::Relaxed), 0);
        assert_eq!((*stmt).streaming_mode, 0);
    }
    crate::pg_statement::rust_stmt_free(stmt);
    assert!(conn_unref(conn));
}
