//! The team pause gate (ADR 0058). Pause means stop: once Core has
//! acknowledged a team's Pause, no session of that team gets another message
//! from Core, and no new session of it gets its first one.
//!
//! Every place that starts a team's session (a supervision turn, a member's
//! assignment, a goal check or diagnosis side session) registers the session
//! here after it started and before its prompt is sent. Closing the gate takes
//! a snapshot of the registered sessions in the same critical section, so a
//! session is either in the snapshot (and halted by the pause) or refused by
//! the gate (and stopped by its starter). In memory only: at startup Core
//! closes the gate of every team stored as paused.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

#[derive(Clone, Default)]
pub(crate) struct TeamGate {
    inner: Arc<Mutex<GateState>>,
}

#[derive(Default)]
struct GateState {
    closed: HashSet<Uuid>,
    /// Sessions registered per team (organization task).
    sessions: HashMap<Uuid, HashSet<Uuid>>,
    /// Sessions a pause is stopping, per team: what the UI shows as
    /// "interrupting" while any of them still has a process.
    halting: HashMap<Uuid, HashSet<Uuid>>,
}

impl TeamGate {
    fn lock(&self) -> MutexGuard<'_, GateState> {
        // Only ids are kept; a panic elsewhere must not wedge every team.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a team's session about to receive its prompt; `false` when
    /// the team is paused (the caller stops the session and sends nothing).
    pub fn register(&self, team: Uuid, session: Uuid) -> bool {
        let mut g = self.lock();
        if g.closed.contains(&team) {
            return false;
        }
        g.sessions.entry(team).or_default().insert(session);
        true
    }

    pub fn unregister(&self, team: Uuid, session: Uuid) {
        let mut g = self.lock();
        if let Some(s) = g.sessions.get_mut(&team) {
            s.remove(&session);
        }
    }

    /// Closes the gate and returns every session registered for the team,
    /// which the caller halts and stops. Closing a closed gate returns the
    /// sessions registered since (none: registration is refused).
    pub fn close(&self, team: Uuid) -> Vec<Uuid> {
        let mut g = self.lock();
        g.closed.insert(team);
        let taken: Vec<Uuid> = g.sessions.remove(&team).unwrap_or_default().into_iter().collect();
        g.halting.entry(team).or_default().extend(taken.iter().copied());
        taken
    }

    /// Opens the gate (the team runs again, or it was never paused).
    pub fn open(&self, team: Uuid) {
        let mut g = self.lock();
        g.closed.remove(&team);
        g.halting.remove(&team);
    }

    pub fn is_closed(&self, team: Uuid) -> bool {
        self.lock().closed.contains(&team)
    }

    /// Adds sessions a pause stops that were not registered here (from Core's
    /// records); they count as interrupting until their process is gone.
    pub fn halting_add(&self, team: Uuid, sessions: &[Uuid]) {
        self.lock().halting.entry(team).or_default().extend(sessions.iter().copied());
    }

    /// The sessions a pause of `team` is stopping.
    pub fn halting(&self, team: Uuid) -> Vec<Uuid> {
        self.lock().halting.get(&team).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_either_in_the_pause_snapshot_or_refused() {
        let g = TeamGate::default();
        let (team, other) = (Uuid::now_v7(), Uuid::now_v7());
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        assert!(g.register(team, a));
        assert!(g.register(other, c));
        assert_eq!(g.close(team), vec![a]);
        assert!(!g.register(team, b), "refused after the pause");
        assert!(g.register(other, Uuid::now_v7()), "other teams are not affected");
        assert!(g.close(team).is_empty());
        assert_eq!(g.halting(team), vec![a]);
        g.open(team);
        assert!(!g.is_closed(team) && g.halting(team).is_empty());
        assert!(g.register(team, b));
    }
}
