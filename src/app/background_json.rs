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
    let value = match serde_json::to_value(value) {
        Ok(value) if !cfg!(test) => value,
        _ => {
            write_json(key, value);
            return;
        }
    };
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
