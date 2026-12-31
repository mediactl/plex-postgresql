use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Instant;

use crate::db_interpose_conn_utils::{log_error, log_info, PthreadMutexGuard};
use crate::db_interpose_helpers::cstr_to_str_or_empty;
use crate::ffi_types::{conn_ref, conn_unref, sqlite3, PgConnection};
use crate::libpq_helpers::{
    rust_pq_clear, rust_pq_connectdb, rust_pq_error_message, rust_pq_exec, rust_pq_finish,
    rust_pq_ntuples, rust_pq_reset, rust_pq_result_status, rust_pq_status,
    rust_pq_transaction_status, PGconn, PGRES_TUPLES_OK,
};

use super::session::{
    apply_session_settings, exec_tuples, pg_set_socket_timeout, CONNECTION_OK, PQTRANS_IDLE,
};
use super::{
    conn_config, conn_db_path, is_library_db, pool, rust_stmt_cache_clear, rust_stmt_cache_drop,
    write_str_to_cbuf, ConnConfig,
};
use crate::log_debug_lazy;
use crate::log_info_lazy;
use crate::pg_password::{conninfo_value, current_password};

fn conn_error_string(pg_conn: *mut PGconn) -> String {
    if pg_conn.is_null() {
        return "<null connection>".to_string();
    }

    let msg = rust_pq_error_message(pg_conn);
    if msg.is_null() {
        "<null>".to_string()
    } else {
        unsafe { CStr::from_ptr(msg).to_string_lossy().into_owned() }
    }
}

/// The connection string a connection is opened with now. The password is
/// asked for each time (`pg_password`): the one the process started with, or
/// what `PLEX_PG_PASSWORD_FILE` holds at this moment.
pub(super) fn build_conninfo(cfg: &ConnConfig, with_keepalives: bool) -> String {
    let password = conninfo_value(&current_password(&cfg.password));
    if with_keepalives {
        format!(
            "host={} port={} dbname={} user={} password={} \
             connect_timeout=5 keepalives=1 keepalives_idle=30 \
             keepalives_interval=10 keepalives_count=3",
            cfg.host, cfg.port, cfg.database, cfg.user, password
        )
    } else {
        format!(
            "host={} port={} dbname={} user={} password={} connect_timeout=5",
            cfg.host, cfg.port, cfg.database, cfg.user, password
        )
    }
}

pub(super) fn create_connection_struct(
    db_path: &str,
    shadow_db: *mut sqlite3,
) -> *mut PgConnection {
    unsafe {
        let conn_ptr = libc::calloc(1, std::mem::size_of::<PgConnection>()) as *mut PgConnection;
        if conn_ptr.is_null() {
            log_error("Failed to allocate pg_connection_t");
            return std::ptr::null_mut();
        }
        // The reference the pool itself holds. calloc zeroed the count, so
        // without this the first statement to let go would free a connection
        // the pool still has in a slot.
        conn_ref(conn_ptr);
        // Use PTHREAD_MUTEX_RECURSIVE to match PgStmt.mutex and prevent
        // self-deadlock when ensure_pg_result_for_metadata calls
        // resolve_column_tables_impl on the same connection.
        let mut attr: libc::pthread_mutexattr_t = std::mem::zeroed();
        if libc::pthread_mutexattr_init(&mut attr as *mut _) != 0 {
            log_error("pthread_mutexattr_init failed for pg_connection_t");
            libc::free(conn_ptr as *mut libc::c_void);
            return std::ptr::null_mut();
        }
        libc::pthread_mutexattr_settype(&mut attr as *mut _, libc::PTHREAD_MUTEX_RECURSIVE);
        let cp = &mut *conn_ptr;
        if libc::pthread_mutex_init(&mut cp.mutex as *mut _, &attr as *const _) != 0 {
            log_error("pthread_mutex_init failed for pg_connection_t");
            libc::pthread_mutexattr_destroy(&mut attr as *mut _);
            libc::free(conn_ptr as *mut libc::c_void);
            return std::ptr::null_mut();
        }
        libc::pthread_mutexattr_destroy(&mut attr as *mut _);
        cp.shadow_db = shadow_db;
        write_str_to_cbuf(&mut cp.db_path, db_path);
        conn_ptr
    }
}

/// Free a connection struct that was never published.
///
/// Only for the failure paths in `create_pool_connection`, where the struct
/// has just been allocated and no slot or statement has seen it. Anything
/// that has been handed out goes through `destroy_pool_connection` instead,
/// which drops a reference rather than freeing outright.
pub(super) fn destroy_connection_struct(conn: *mut PgConnection) {
    conn_unref(conn);
}

#[cfg(test)]
thread_local! {
    /// The pool connections this thread tried to make.
    pub(super) static CREATE_ATTEMPTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(super) fn create_pool_connection(db_path: *const c_char) -> *mut c_void {
    #[cfg(test)]
    CREATE_ATTEMPTS.with(|c| c.set(c.get() + 1));
    let cfg = conn_config();
    log_debug_lazy!(
        "create_pool_connection: host='{}' port={} db='{}' user='{}' schema='{}'",
        cfg.host,
        cfg.port,
        cfg.database,
        cfg.user,
        cfg.schema
    );

    if cfg.host.is_empty() || cfg.port == 0 {
        log_error(&format!(
            "Pool connection skipped: config not loaded (host='{}' port={}). Check PLEX_PG_HOST/PLEX_PG_PORT env vars.",
            cfg.host, cfg.port
        ));
        return std::ptr::null_mut();
    }

    let db_path_str = if db_path.is_null() {
        ""
    } else {
        unsafe { cstr_to_str_or_empty(db_path) }
    };

    let conn_ptr = create_connection_struct(db_path_str, std::ptr::null_mut());
    if conn_ptr.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: conn_ptr was just allocated and is non-null.
    let conn = unsafe { &mut *conn_ptr };

    let conninfo = build_conninfo(cfg, true);
    let conninfo_c = match CString::new(conninfo) {
        Ok(s) => s,
        Err(_) => {
            destroy_connection_struct(conn_ptr);
            return std::ptr::null_mut();
        }
    };

    conn.conn = rust_pq_connectdb(conninfo_c.as_ptr());
    if rust_pq_status(conn.conn) != CONNECTION_OK {
        log_error(&format!(
            "Pool connection failed: {}",
            conn_error_string(conn.conn)
        ));
        if !conn.conn.is_null() {
            rust_pq_finish(conn.conn);
        }
        conn.conn = std::ptr::null_mut();
    } else {
        pg_set_socket_timeout(conn.conn);
        apply_session_settings(conn.conn, &cfg.schema, true, false);
        conn.is_pg_active = 1;
        // Only publish the pointer after libpq connect + session setup has
        // succeeded. During startup Plex opens many DB handles in parallel;
        // exposing a half-initialized pool connection widens races for
        // cleanup/invariant code that only needs to reason about fully
        // usable live connections.
        pool().note_live_pool_connection(conn_ptr as *const c_void);
    }

    conn_ptr as *mut c_void
}

/// Close a pooled connection and let go of the pool's reference to it.
///
/// The struct outlives this call whenever a statement still points at it.
/// PgStmt holds its connection as a raw `*mut PgConnection`, and freeing the
/// struct regardless is what killed Plex: every statement was left pointing
/// into freed memory, and `errmsg_impl` hands Plex a pointer straight into
/// `conn.last_error`. `reap_idle` did it on a timer, gated by
/// PLEX_PG_IDLE_TIMEOUT, which is why raising that timeout stopped the
/// crashes — nothing was being reaped, so nothing was being freed.
///
/// The connection is closed and marked inactive either way, so a statement
/// that still holds it finds a connection which says, truthfully, that it is
/// not usable. Sixty-four places already check `is_pg_active` before touching
/// one; none of them can check for freed memory. The struct itself goes when
/// the last statement lets go.
pub(super) fn destroy_pool_connection(conn: *mut c_void) {
    let conn_ptr = conn as *mut PgConnection;
    if conn_ptr.is_null() {
        return;
    }
    pool().forget_live_pool_connection(conn_ptr as *const c_void);
    rust_stmt_cache_drop(conn_ptr as *mut c_void);
    // SAFETY: conn_ptr is non-null, and the pool's own reference is still
    // held until the unref below, so the struct cannot go away underneath us.
    let conn = unsafe { &mut *conn_ptr };
    if !conn.conn.is_null() {
        rust_pq_finish(conn.conn);
        conn.conn = std::ptr::null_mut();
    }
    // Ordering matters to a statement that is already inside this struct: the
    // handle goes first, then the flag that tells everyone it has gone.
    conn.is_pg_active = 0;
    conn.streaming_active.store(0, Ordering::Release);

    // The pool's reference. Whoever holds the last one does the freeing.
    conn_unref(conn_ptr);
}

/// Close an idle pooled connection's server session and keep its place.
///
/// What goes is the PostgreSQL backend, with every plan it had cached. What
/// stays is the struct, its slot, the slot's owner and the handles recorded
/// on it, so nothing that points here is left pointing at freed memory: this
/// is the state `reconnect_conn` leaves after a connect that failed, and the
/// next acquire by the slot's thread finds the connection not OK and
/// reconnects it (`phase1_existing_ready`), as it does after a failover.
///
/// Only called by the idle parker, on a slot it holds RECONNECTING. Refuses,
/// returning false, when the connection is in use: its mutex is held, a
/// stream is open on it or a transaction is.
pub(super) fn park_connection(conn: *mut c_void) -> bool {
    let conn_ptr = conn as *mut PgConnection;
    if conn_ptr.is_null() {
        return false;
    }
    // SAFETY: conn_ptr is non-null, and a slot that is not FREE keeps the
    // pool's reference to its struct.
    let conn = unsafe { &mut *conn_ptr };
    if unsafe { libc::pthread_mutex_trylock(&mut conn.mutex as *mut _) } != 0 {
        return false;
    }
    // SAFETY: the trylock above succeeded, so this thread holds the mutex.
    let mut conn_guard = unsafe { PthreadMutexGuard::adopt(&mut conn.mutex as *mut _) };
    let idle = !conn.conn.is_null()
        && conn.streaming_active.load(Ordering::SeqCst) == 0
        && !super::txn::in_transaction(conn_ptr)
        && rust_pq_transaction_status(conn.conn) == PQTRANS_IDLE;
    if idle {
        // No DEALLOCATE: the session that held the statements is going.
        rust_stmt_cache_drop(conn_ptr as *mut c_void);
        rust_pq_finish(conn.conn);
        conn.conn = std::ptr::null_mut();
        // As in destroy_pool_connection: the handle first, then the flag.
        conn.is_pg_active = 0;
    }
    unsafe { conn_guard.unlock() };
    idle
}

/// Whether a pooled connection has a server session at all: false for one
/// the idle parker closed. Reads the pointer, never what it points at.
pub(super) fn conn_has_session(conn: *mut c_void) -> bool {
    let conn_ptr = conn as *mut PgConnection;
    // SAFETY: only the pointer field is read.
    !conn_ptr.is_null() && unsafe { !(*conn_ptr).conn.is_null() }
}

pub(super) fn check_conn_ok(conn: *mut c_void) -> bool {
    let conn_ptr = conn as *mut PgConnection;
    if conn_ptr.is_null() {
        return false;
    }
    // SAFETY: conn_ptr is non-null after the check above.
    let conn = unsafe { &*conn_ptr };
    !conn.conn.is_null() && rust_pq_status(conn.conn) == CONNECTION_OK
}

pub(super) fn reset_conn(conn: *mut c_void) -> bool {
    let conn_ptr = conn as *mut PgConnection;
    if conn_ptr.is_null() {
        return false;
    }
    // SAFETY: conn_ptr is non-null after the check above.
    let conn = unsafe { &mut *conn_ptr };
    if conn.conn.is_null() {
        return false;
    }
    rust_pq_reset(conn.conn);
    // A reset backend has no stream and no transaction, whatever the flags
    // said; a streaming_active left set here kept the slot unusable.
    conn.streaming_active.store(0, Ordering::Release);
    super::txn::forget_connection(conn_ptr);
    if rust_pq_status(conn.conn) != CONNECTION_OK {
        return false;
    }
    pg_set_socket_timeout(conn.conn);
    let cfg = conn_config();
    apply_session_settings(conn.conn, &cfg.schema, false, false);
    true
}

pub(super) fn reconnect_conn(raw_conn: *mut c_void) -> bool {
    let conn_ptr = raw_conn as *mut PgConnection;
    if conn_ptr.is_null() {
        return false;
    }
    let cfg = conn_config();
    let conninfo = build_conninfo(cfg, true);
    let conninfo_c = match CString::new(conninfo) {
        Ok(s) => s,
        Err(_) => return false,
    };
    // SAFETY: conn_ptr is non-null after the check above.
    let conn = unsafe { &mut *conn_ptr };
    let _conn_guard = unsafe { PthreadMutexGuard::lock(&mut conn.mutex as *mut _) };
    if !conn.conn.is_null() {
        rust_pq_finish(conn.conn);
        conn.conn = std::ptr::null_mut();
    }
    conn.streaming_active.store(0, Ordering::Release);
    super::txn::forget_connection(conn_ptr);

    let new_pg = rust_pq_connectdb(conninfo_c.as_ptr());
    if rust_pq_status(new_pg) == CONNECTION_OK {
        pg_set_socket_timeout(new_pg);
        apply_session_settings(new_pg, &cfg.schema, false, false);
        conn.conn = new_pg;
        conn.is_pg_active = 1;
        return true;
    }

    log_error(&format!(
        "Pool: reconnect failed: {}",
        conn_error_string(new_pg)
    ));
    if !new_pg.is_null() {
        rust_pq_finish(new_pg);
    }
    conn.conn = std::ptr::null_mut();
    conn.is_pg_active = 0;
    false
}

pub(super) fn get_txn_status(conn: *mut c_void) -> i32 {
    let conn_ptr = conn as *mut PgConnection;
    if conn_ptr.is_null() {
        return 0;
    }
    // SAFETY: conn_ptr is non-null after the check above.
    let conn = unsafe { &*conn_ptr };
    if conn.conn.is_null() {
        return 0;
    }
    rust_pq_transaction_status(conn.conn)
}

pub(super) fn close_handle_connection(conn_ptr: *mut PgConnection) {
    if conn_ptr.is_null() {
        return;
    }
    rust_stmt_cache_clear(conn_ptr as *mut c_void);
    rust_stmt_cache_drop(conn_ptr as *mut c_void);
    // SAFETY: conn_ptr is non-null after the check above.
    let conn = unsafe { &mut *conn_ptr };
    let _conn_guard = unsafe { PthreadMutexGuard::lock(&mut conn.mutex as *mut _) };
    if !conn.conn.is_null() {
        rust_pq_finish(conn.conn);
        conn.conn = std::ptr::null_mut();
    }
    drop(_conn_guard);
    destroy_connection_struct(conn_ptr);
}

#[no_mangle]
pub extern "C" fn rust_pg_connect(
    db_path: *const c_char,
    shadow_db: *mut sqlite3,
) -> *mut PgConnection {
    let db_path_str = if db_path.is_null() {
        ""
    } else {
        unsafe { cstr_to_str_or_empty(db_path) }
    };

    let conn_ptr = create_connection_struct(db_path_str, shadow_db);
    if conn_ptr.is_null() {
        return std::ptr::null_mut();
    }

    // SAFETY: conn_ptr was just allocated and is non-null.
    let conn = unsafe { &mut *conn_ptr };

    if is_library_db(db_path_str) {
        conn.conn = std::ptr::null_mut();
        conn.is_pg_active = 1;
        log_info_lazy!("PostgreSQL pool-only connection for: {}", db_path_str);
        return conn_ptr;
    }

    let cfg = conn_config();
    let conninfo = build_conninfo(cfg, false);
    let conninfo_c = match CString::new(conninfo) {
        Ok(s) => s,
        Err(_) => return conn_ptr,
    };

    conn.conn = rust_pq_connectdb(conninfo_c.as_ptr());
    if rust_pq_status(conn.conn) != CONNECTION_OK {
        log_error(&format!(
            "PostgreSQL connection failed: {}",
            conn_error_string(conn.conn)
        ));
        if !conn.conn.is_null() {
            rust_pq_finish(conn.conn);
        }
        conn.conn = std::ptr::null_mut();
    } else {
        // A guide whose schema nobody has made yet (its DVR was created
        // since the last start) stays the SQLite file it is: no handle is
        // registered, so every statement reaches SQLite as before the shim
        // served guides.
        if let Some(schema) = crate::db_interpose_helpers::epg_schema_for_path(db_path_str) {
            if !schema_exists(conn.conn, &schema) {
                log_info(&format!(
                    "Live TV guide {} has no schema {} in PostgreSQL: it stays SQLite",
                    db_path_str, schema
                ));
                rust_pq_finish(conn.conn);
                conn.conn = std::ptr::null_mut();
                destroy_connection_struct(conn_ptr);
                return std::ptr::null_mut();
            }
        }
        log_info_lazy!("PostgreSQL connected for: {}", db_path_str);
        pg_set_socket_timeout(conn.conn);
        let (schema, guide) = handle_session(db_path_str, &cfg.schema);
        apply_session_settings(conn.conn, &schema, false, guide);
        conn.is_pg_active = 1;
    }

    conn_ptr
}

/// The schema a handle's own connection runs in -- a Live TV guide's (or a
/// load's), else `library_schema` -- and whether it is a guide's, whose
/// session runs with no statement timeout (`session_statement_timeout_sql`).
pub(super) fn handle_session(db_path: &str, library_schema: &str) -> (String, bool) {
    match crate::db_interpose_helpers::epg_schema_for_path(db_path) {
        Some(schema) => (schema, true),
        None => (library_schema.to_string(), false),
    }
}

/// Whether `schema` exists. Only called with an `epg_<hex>` name, which
/// needs no quoting.
fn schema_exists(pg_conn: *mut PGconn, schema: &str) -> bool {
    let sql = format!("SELECT 1 FROM pg_namespace WHERE nspname = '{}'", schema);
    let Ok(cs) = CString::new(sql) else {
        return false;
    };
    let res = rust_pq_exec(pg_conn, cs.as_ptr());
    let found =
        !res.is_null() && rust_pq_result_status(res) == PGRES_TUPLES_OK && rust_pq_ntuples(res) > 0;
    if !res.is_null() {
        rust_pq_clear(res);
    }
    found
}

/// What making a handle's own session came to.
pub(super) enum HandleSession {
    /// Connected, in the handle's schema, with its session settings.
    Ready(*mut PGconn),
    /// PostgreSQL did not answer; the text is libpq's.
    Unreachable(String),
    /// A Live TV guide nobody has made a schema for.
    NoSchema,
}

/// Connect the session a blobs or guide handle owns: the connection, the
/// guide's schema looked for, the socket timeout and the session settings,
/// as `rust_pg_connect` does at the open.
fn open_handle_session(db_path: &str) -> HandleSession {
    #[cfg(test)]
    if let Some(answer) = NEXT_HANDLE_SESSION.with(|next| next.borrow_mut().pop_front()) {
        HANDLE_SESSION_ATTEMPTS.with(|n| n.set(n.get() + 1));
        return answer;
    }
    let cfg = conn_config();
    let Ok(conninfo_c) = CString::new(build_conninfo(cfg, false)) else {
        return HandleSession::Unreachable("the connection string holds a NUL".to_string());
    };
    let pg = rust_pq_connectdb(conninfo_c.as_ptr());
    if rust_pq_status(pg) != CONNECTION_OK {
        let why = conn_error_string(pg);
        if !pg.is_null() {
            rust_pq_finish(pg);
        }
        return HandleSession::Unreachable(why);
    }
    let (schema, guide) = handle_session(db_path, &cfg.schema);
    if guide && !schema_exists(pg, &schema) {
        rust_pq_finish(pg);
        return HandleSession::NoSchema;
    }
    pg_set_socket_timeout(pg);
    apply_session_settings(pg, &schema, false, guide);
    HandleSession::Ready(pg)
}

// What `open_handle_session` answers next on this thread, for the tests: no
// PostgreSQL is behind them, and a `Ready` they queue carries a pointer
// nothing may hand to libpq.
#[cfg(test)]
thread_local! {
    pub(crate) static NEXT_HANDLE_SESSION: std::cell::RefCell<std::collections::VecDeque<HandleSession>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    pub(crate) static HANDLE_SESSION_ATTEMPTS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// How long every handle waits, after a session could not be made, before
/// one is tried again. A connect to a host that does not answer costs its
/// `connect_timeout`, and a guide request prepares and steps many statements:
/// without the wait each of them would pay it.
pub(super) const REVIVE_INTERVAL_MS: u64 = 1000;

/// The time, on `monotonic_ms`'s clock, before which no handle's session is
/// attempted; 0 when the last attempt succeeded. The process's, so that one
/// handle's failure spares the others the same wait for a connect; a test
/// has its own, since the tests of one binary run side by side.
#[cfg(not(test))]
static REVIVE_NOT_BEFORE_MS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
thread_local! {
    static REVIVE_NOT_BEFORE_MS: AtomicU64 = const { AtomicU64::new(0) };
}

fn revive_not_before() -> u64 {
    #[cfg(not(test))]
    return REVIVE_NOT_BEFORE_MS.load(Ordering::Acquire);
    #[cfg(test)]
    REVIVE_NOT_BEFORE_MS.with(|at| at.load(Ordering::Acquire))
}

fn set_revive_not_before(at_ms: u64) {
    #[cfg(not(test))]
    REVIVE_NOT_BEFORE_MS.store(at_ms, Ordering::Release);
    #[cfg(test)]
    REVIVE_NOT_BEFORE_MS.with(|at| at.store(at_ms, Ordering::Release));
}

/// Attempts that have failed since one last succeeded, for the log.
static REVIVE_FAILURES: AtomicU32 = AtomicU32::new(0);

/// Milliseconds on a clock that only goes forward, never 0.
fn monotonic_ms() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64 + 1
}

#[cfg(test)]
pub(crate) fn reset_revive_for_tests() {
    set_revive_not_before(0);
    NEXT_HANDLE_SESSION.with(|next| next.borrow_mut().clear());
    HANDLE_SESSION_ATTEMPTS.with(|n| n.set(0));
}

/// Let the next attempt through as if `REVIVE_INTERVAL_MS` had passed.
#[cfg(test)]
pub(crate) fn expire_revive_wait_for_tests() {
    set_revive_not_before(0);
}

/// Make the session of a blobs or guide handle that has none: one lost
/// while PostgreSQL was away, or never made because it was away at the open.
/// True when the handle has a session on return.
///
/// The library's statements run on pool slots, and the pool makes a slot's
/// connection again at the next acquire. A blobs or guide handle owns its
/// one connection, and until 2026-12-31 nothing made that one again: the
/// step and exec paths try a `PQreset` and a fresh connect when they find
/// it bad, and when both fail -- PostgreSQL is still away -- they close it
/// and clear `is_pg_active`, after which `rust_pg_find_connection` answered
/// null for the handle for the life of the process. On a rig, after three
/// minutes without PostgreSQL, the library answered again and every Live TV
/// guide route answered 500 until Plex was restarted.
///
/// A registered handle that is not the library's is PostgreSQL's with or
/// without a session (`handle_is_pg_backed`), and this is called at each
/// lookup that finds it without one. An attempt that fails holds every
/// handle off for `REVIVE_INTERVAL_MS`; in between, the lookup answers null
/// and the statement is refused (`refuse_without_pool_connection`,
/// `step_without_connection`), never run on the shadow.
///
/// A guide whose handle was opened while PostgreSQL was away was registered
/// without the look for its schema that `rust_pg_connect` makes. It is made
/// here, and a guide with no schema is marked `stays_sqlite`: the SQLite
/// file it is, from then on.
pub(super) fn revive_handle_session(conn_ptr: *mut PgConnection) -> bool {
    if conn_ptr.is_null() {
        return false;
    }
    // SAFETY: conn_ptr is non-null, and a registered handle's struct lives
    // until the handle is closed, on the thread that is using it now.
    let conn = unsafe { &mut *conn_ptr };
    if conn.stays_sqlite.load(Ordering::Acquire) != 0 {
        return false;
    }
    if monotonic_ms() < revive_not_before() {
        return false;
    }

    let mut conn_guard = unsafe { PthreadMutexGuard::lock(&mut conn.mutex as *mut _) };
    // Another thread made it, or failed to, while this one waited.
    if conn.is_pg_active != 0 && !conn.conn.is_null() {
        unsafe { conn_guard.unlock() };
        return true;
    }
    if monotonic_ms() < revive_not_before() {
        unsafe { conn_guard.unlock() };
        return false;
    }

    // Nothing of the session that went is carried over: its prepared
    // statements, a stream that was open on it, its transaction.
    if !conn.conn.is_null() {
        rust_pq_finish(conn.conn);
        conn.conn = std::ptr::null_mut();
    }
    conn.is_pg_active = 0;
    rust_stmt_cache_drop(conn_ptr as *mut c_void);
    conn.streaming_active.store(0, Ordering::Release);
    super::txn::forget_connection(conn_ptr);

    let path = conn_db_path(conn);
    let made = match open_handle_session(&path) {
        HandleSession::Ready(pg) => {
            conn.conn = pg;
            conn.is_pg_active = 1;
            set_revive_not_before(0);
            let failed = REVIVE_FAILURES.swap(0, Ordering::AcqRel);
            log_info(&format!(
                "PostgreSQL session made again for {} ({} attempt(s) failed first)",
                path, failed
            ));
            true
        }
        HandleSession::Unreachable(why) => {
            set_revive_not_before(monotonic_ms() + REVIVE_INTERVAL_MS);
            let failed = REVIVE_FAILURES.fetch_add(1, Ordering::AcqRel) + 1;
            if failed == 1 || failed.is_multiple_of(30) {
                log_error(&format!(
                    "PostgreSQL session for {} not made (attempt {}), trying again in {} ms: {}",
                    path,
                    failed,
                    REVIVE_INTERVAL_MS,
                    why.trim_end()
                ));
            }
            false
        }
        HandleSession::NoSchema => {
            conn.stays_sqlite.store(1, Ordering::Release);
            log_info(&format!(
                "Live TV guide {} has no schema in PostgreSQL: it stays SQLite",
                path
            ));
            false
        }
    };
    unsafe { conn_guard.unlock() };
    made
}

#[no_mangle]
pub extern "C" fn rust_pg_ensure_connection(conn_ptr: *mut PgConnection) -> i32 {
    if conn_ptr.is_null() {
        return 0;
    }
    // SAFETY: conn_ptr is non-null after the check above. This is an FFI
    // entry point so we convert the raw pointer to a safe reference here.
    let conn = unsafe { &mut *conn_ptr };

    let mut conn_guard = unsafe { PthreadMutexGuard::lock(&mut conn.mutex as *mut _) };

    if !conn.conn.is_null() && rust_pq_status(conn.conn) == CONNECTION_OK {
        if exec_tuples(conn.conn, "SELECT 1") {
            unsafe { conn_guard.unlock() };
            return 1;
        }
        log_info("Connection health check failed, will reconnect");
    }

    if !conn.conn.is_null() {
        rust_pq_finish(conn.conn);
        conn.conn = std::ptr::null_mut();
    }

    let cfg = conn_config();
    let conninfo = build_conninfo(cfg, false);
    let conninfo_c = match CString::new(conninfo) {
        Ok(s) => s,
        Err(_) => {
            conn.is_pg_active = 0;
            unsafe { conn_guard.unlock() };
            return 0;
        }
    };

    conn.conn = rust_pq_connectdb(conninfo_c.as_ptr());
    if rust_pq_status(conn.conn) != CONNECTION_OK {
        log_error(&format!(
            "PostgreSQL reconnection failed: {}",
            conn_error_string(conn.conn)
        ));
        if !conn.conn.is_null() {
            rust_pq_finish(conn.conn);
        }
        conn.conn = std::ptr::null_mut();
        conn.is_pg_active = 0;
        unsafe { conn_guard.unlock() };
        return 0;
    }

    log_info("PostgreSQL reconnected successfully");
    pg_set_socket_timeout(conn.conn);
    let (schema, guide) = handle_session(&conn_db_path(conn), &cfg.schema);
    apply_session_settings(conn.conn, &schema, false, guide);
    conn.is_pg_active = 1;
    unsafe { conn_guard.unlock() };
    1
}

#[no_mangle]
pub extern "C" fn rust_pg_close(conn: *mut PgConnection) {
    close_handle_connection(conn);
}
