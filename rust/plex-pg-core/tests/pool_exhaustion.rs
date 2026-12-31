use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct Pool {
    slots: Mutex<Vec<bool>>, // true = in use
}

impl Pool {
    fn new(size: usize) -> Self {
        Self {
            slots: Mutex::new(vec![false; size]),
        }
    }

    fn acquire(&self, timeout: Duration) -> Option<usize> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let mut slots = self.slots.lock().unwrap();
                if let Some((idx, slot)) = slots.iter_mut().enumerate().find(|(_, s)| !**s) {
                    *slot = true;
                    return Some(idx);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn release(&self, idx: usize) {
        let mut slots = self.slots.lock().unwrap();
        if let Some(slot) = slots.get_mut(idx) {
            *slot = false;
        }
    }
}

// Both slots are taken before a waiter starts. Four threads racing for them
// said nothing when the two that hold a slot for 80 ms were scheduled last:
// the other two took a slot, gave it back at once, and no one timed out (seen
// failing on a loaded machine).
#[test]
fn pool_exhaustion_times_out_under_pressure() {
    let pool = Arc::new(Pool::new(2));
    let held: Vec<usize> = (0..2)
        .map(|_| {
            pool.acquire(Duration::from_millis(30))
                .expect("a free slot")
        })
        .collect();

    let timeouts = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let pool = pool.clone();
        let timeouts = timeouts.clone();
        handles.push(thread::spawn(move || {
            match pool.acquire(Duration::from_millis(30)) {
                Some(idx) => pool.release(idx),
                None => {
                    timeouts.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    assert_eq!(
        timeouts.load(Ordering::Relaxed),
        2,
        "every waiter times out while both slots are held"
    );

    for idx in held {
        pool.release(idx);
    }
    assert!(
        pool.acquire(Duration::from_millis(30)).is_some(),
        "a released slot is taken again"
    );
}
