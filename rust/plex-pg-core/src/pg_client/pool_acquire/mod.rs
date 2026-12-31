use std::cell::Cell;
use std::ffi::CString;
use std::os::raw::{c_char, c_void};

use super::threading::current_thread_id;
use super::{pool, PoolManager};

mod maintenance;
mod pathing;
mod phases;
mod retry;
mod shared;

pub(crate) use maintenance::maintenance_due;
use maintenance::reclaim_zombies_and_reap;
use pathing::{remember_library_path, resolve_selected_pool_path};
use phases::{
    phase1_existing_ready, phase2_reuse_existing, phase3_create_empty, phase4_reclaim_error,
    phase5_autogrow,
};
use retry::phase6_retry;
use shared::{AcquireCtx, AcquireDecision};

pub(super) fn pool_get_connection_inner(db_path: *const c_char) -> *mut c_void {
    pool_get_connection_inner_excluding(db_path, std::ptr::null())
}

pub(super) fn pool_get_connection_inner_excluding(
    db_path: *const c_char,
    exclude_conn: *const c_void,
) -> *mut c_void {
    acquire_on(pool(), db_path, exclude_conn)
}

/// The acquire itself, on an explicit pool so a test can run it on one it
/// owns; production goes through `pool_get_connection_inner_excluding`.
pub(super) fn acquire_on(
    pm: &PoolManager,
    db_path: *const c_char,
    exclude_conn: *const c_void,
) -> *mut c_void {
    let selected_path = match resolve_selected_pool_path(pm, db_path, exclude_conn) {
        Some(path) => path,
        None => return std::ptr::null_mut(),
    };
    let selected_path_c =
        CString::new(selected_path.clone()).expect("selected library path cannot contain NUL");
    let db_path = selected_path_c.as_ptr();
    let current_thread = current_thread_id();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    remember_library_path(pm, &selected_path);

    let connect_failed = Cell::new(false);
    let ctx = AcquireCtx {
        pm,
        current_thread,
        now,
        pool_size: pm.pool_size(),
        db_path,
        exclude_conn,
        connect_failed: &connect_failed,
    };

    // Shrinking is a matter of time, not of demand. On a warm pool every
    // thread already owns a READY slot, so phase 1 answers every acquire and
    // the pass below it -- the only place idle connections were reclaimed and
    // reaped -- never ran again after the last burst: three pods held 35-48
    // PostgreSQL connections idle for a quarter of an hour. So the pass also
    // runs on the reaper's cadence whatever the acquire does next, at the
    // price of one atomic load per acquire when it is not due.
    if maintenance_due(pm, now) {
        reclaim_zombies_and_reap(&ctx);
    }

    if let AcquireDecision::Return(conn) = phase1_existing_ready(&ctx) {
        return conn;
    }

    // A thread that needs a slot reclaims now, whether or not the pass is due.
    reclaim_zombies_and_reap(&ctx);

    if let AcquireDecision::Return(conn) = phase2_reuse_existing(&ctx) {
        return conn;
    }
    if let AcquireDecision::Return(conn) = phase3_create_empty(&ctx) {
        return conn;
    }
    if let AcquireDecision::Return(conn) = phase4_reclaim_error(&ctx) {
        return conn;
    }
    if let AcquireDecision::Return(conn) = phase5_autogrow(&ctx) {
        return conn;
    }

    phase6_retry(&ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pg_client::connection_lifecycle::CREATE_ATTEMPTS;
    use crate::pg_client::SLOT_ERROR;
    use std::sync::atomic::Ordering;

    /// One round of an acquire with PostgreSQL unreachable: a test process
    /// has no connection settings, so every connection it tries to make
    /// fails, as each does against a server that is down.
    ///
    /// A round tried one for every empty slot and every slot in error, then
    /// grew the pool by one, and each of the retries after it did the same:
    /// "Pool: failed to create connection for slot 12" to slot 33 inside one
    /// acquire while PostgreSQL restarted (2026-12-31), eleven seconds with
    /// the name failing to resolve at once, and five seconds an attempt
    /// against a host that does not answer. The first failure ends the
    /// round's attempts (upstream 61e037b).
    #[test]
    fn a_round_stops_connecting_at_the_first_failure() {
        let pm = PoolManager::new(8, 64);
        for i in 5..8 {
            pm.slots[i].state.store(SLOT_ERROR, Ordering::Relaxed);
        }
        let configured = pm.configured_size.load(Ordering::Relaxed);
        let connect_failed = Cell::new(false);
        let ctx = AcquireCtx {
            pm: &pm,
            current_thread: current_thread_id(),
            now: 0,
            pool_size: pm.pool_size(),
            db_path: c"/data/com.plexapp.plugins.library.db".as_ptr(),
            exclude_conn: std::ptr::null(),
            connect_failed: &connect_failed,
        };
        CREATE_ATTEMPTS.with(|c| c.set(0));
        assert!(matches!(
            phase3_create_empty(&ctx),
            AcquireDecision::Continue
        ));
        assert!(matches!(
            phase4_reclaim_error(&ctx),
            AcquireDecision::Continue
        ));
        assert!(matches!(phase5_autogrow(&ctx), AcquireDecision::Continue));
        assert!(connect_failed.get());
        assert_eq!(
            CREATE_ATTEMPTS.with(|c| c.get()),
            1,
            "connections tried in one round"
        );
        assert_eq!(
            pm.configured_size.load(Ordering::Relaxed),
            configured,
            "the pool did not grow"
        );
    }
}
