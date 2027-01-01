//! Tells the open pages of the library that the files of their person changed. In memory only: after a restart each
//! page asks for its list once.

use std::collections::HashMap;

use tokio::sync::watch;

#[derive(Default)]
struct State {
    /// By account.
    versions: HashMap<i64, i64>,
    stopping: bool,
}

pub struct Changes {
    /// Of an account without a change yet: higher than any of the process before.
    first: i64,
    state: watch::Sender<State>,
}

impl Changes {
    pub fn new(now: i64) -> Self {
        Self {
            first: now,
            state: watch::Sender::default(),
        }
    }

    fn of(&self, state: &State, account: i64) -> i64 {
        state.versions.get(&account).copied().unwrap_or(self.first)
    }

    /// Read before the list that it describes.
    pub fn version(&self, account: i64) -> i64 {
        self.of(&self.state.borrow(), account)
    }

    pub fn add(&self, account: i64) {
        self.state.send_modify(|state| {
            let next = self.of(state, account) + 1;
            state.versions.insert(account, next);
        });
    }

    /// Returns once the version is another than `seen`, or the server stops.
    pub async fn wait(&self, account: i64, seen: i64) {
        let mut state = self.state.subscribe();
        let news = |state: &State| state.stopping || self.of(state, account) != seen;
        // An error: the sender is gone, and with it the server.
        let _ = state.wait_for(news).await;
    }

    /// A stop waits for all answers.
    pub fn stop(&self) {
        self.state.send_modify(|state| state.stopping = true);
    }
}
