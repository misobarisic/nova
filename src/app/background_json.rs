//! Small UI-owned JSON documents written off the UI thread. `write_json`
//! first waits for every queued commit and its local sync (the persistence
//! barrier) and then commits; search history paid that on the UI thread for
//! every search. One writer keeps the order; the newest value per profile and
//! key waits here, and [`read`] sees it before storage.
use super::*;
use std::collections::VecDeque;

type Write = (u64, profiles::Context, &'static str, serde_json::Value);

struct Writes {
    pending: VecDeque<Write>,
    next: u64,
    running: bool,
}

static WRITES: Mutex<Writes> = Mutex::new(Writes {
    pending: VecDeque::new(),
    next: 0,
    running: false,
});

static DRAINED: std::sync::Condvar = std::sync::Condvar::new();

fn same_profile(a: &profiles::Context, b: &profiles::Context) -> bool {
    a.id == b.id && a.epoch == b.epoch
}

/// `read_json`, but a value still waiting for the writer wins.
pub(super) fn read<T: serde::de::DeserializeOwned>(key: &'static str) -> Option<T> {
    let context = profiles::capture();
    let pending = WRITES
        .lock()
        .unwrap()
        .pending
        .iter()
        .rev()
        .find(|(_, owner, pending, _)| *pending == key && same_profile(owner, &context))
        .map(|(.., value)| value.clone());
    match pending {
        Some(value) => serde_json::from_value(value).ok(),
        None => read_json(key),
    }
}

/// `write_json` on the writer thread.
pub(super) fn write(key: &'static str, value: &(impl Serialize + ?Sized)) {
    match serde_json::to_value(value) {
        Ok(value) if !cfg!(test) => queue(key, value),
        _ => write_json(key, value),
    }
}

/// Wait until everything handed to [`write`] is stored: before the process
/// may be killed. Bounded, so a stuck disk cannot hold the shutdown for good.
pub(super) fn flush() {
    let writes = WRITES.lock().unwrap();
    let _ = DRAINED
        .wait_timeout_while(writes, std::time::Duration::from_secs(10), |writes| {
            writes.running
        })
        .unwrap();
}

fn queue(key: &'static str, value: serde_json::Value) {
    let context = profiles::capture();
    let mut writes = WRITES.lock().unwrap();
    writes.next += 1;
    let sequence = writes.next;
    match writes
        .pending
        .iter_mut()
        .find(|(_, owner, pending, _)| *pending == key && same_profile(owner, &context))
    {
        Some(entry) => {
            entry.0 = sequence;
            entry.3 = value;
        }
        None => writes.pending.push_back((sequence, context, key, value)),
    }
    if std::mem::replace(&mut writes.running, true) {
        return;
    }
    drop(writes);
    if std::thread::Builder::new()
        .name("nova-json-save".into())
        .spawn(drain)
        .is_err()
    {
        drain();
    }
}

fn drain() {
    loop {
        let front = {
            let mut writes = WRITES.lock().unwrap();
            let front = writes.pending.front().cloned();
            if front.is_none() {
                writes.running = false;
                DRAINED.notify_all();
            }
            front
        };
        let Some((sequence, context, key, value)) = front else {
            return;
        };
        profiles::with_context(context, || write_json(key, &value));
        // Readers saw the pending value until now; a replaced one stays
        // queued (with a new sequence) for the next pass.
        let mut writes = WRITES.lock().unwrap();
        if writes
            .pending
            .front()
            .is_some_and(|(seen, ..)| *seen == sequence)
        {
            writes.pending.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_waiting_value_is_read_back_and_flush_stores_it() {
        crate::app::profile_actions_tests::isolated(
            concat!(
                module_path!(),
                "::a_waiting_value_is_read_back_and_flush_stores_it"
            ),
            |fixture| {
                fixture.stop_actors();
                const KEY: &str = "held-user-data";
                let (gate, entered) = persistence::hold_next_save();
                persistence::write_progress(&fixture.bridge.shared.lock().unwrap().progress);
                entered.recv_timeout(Duration::from_secs(5)).unwrap();
                // Neither call waits for the save that is held.
                queue(KEY, 1.into());
                queue(KEY, 2.into());
                assert_eq!(read::<i32>(KEY), Some(2));
                assert_eq!(read_json::<i32>(KEY), None);
                gate.release();
                flush();
                assert_eq!(read_json::<i32>(KEY), Some(2));
                assert!(WRITES.lock().unwrap().pending.is_empty());
            },
        );
    }
}
