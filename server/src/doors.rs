//! W7: the doors of houses, shops and gates that players open and shut (blob::KIND_DOOR; client/doors.h). The game
//! names each by a number made from its place on the map, the same in every game.
//!
//! The game of the player who moves one says how far open it is, and the others in its routing bucket open theirs as
//! far: those near it while it moves, all of them once it stands. One left open is kept for who comes later; a shut
//! one is as the map has it, and is forgotten. One game at a time, as with loose objects (moved.rs).
//!
//! Locks (blob::KIND_DOOR_LOCK) are a server script's word (`VimpSetDoorLocked`), by routing bucket, never a player's.

use std::collections::BTreeMap;

use crate::combat::{dist, Bucket};
use vimp_proto::blob::Door;

/// Kept in all; the one told longest ago goes first.
pub const MAX_DOORS: usize = 1024;
/// A door farther than this from the player who moves it is refused (metres).
pub const REACH_M: f32 = 60.0;
pub const HOLD_MS: u64 = 1_500;
/// Messages a second from one player, and at once.
pub const RATE: f64 = 20.0;
pub const BURST: f64 = 100.0;
/// Doors a script holds locked or unlocked, in all routing buckets.
pub const MAX_LOCKS: usize = 4096;

#[derive(Debug, Clone, Copy)]
struct Kept {
    d: Door,
    by: u16,
    at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// Tell the others this.
    Tell(Door),
    /// Another player moves it: tell this one how it is.
    Theirs(Door),
    Refused,
}

/// The doors scripts hold locked (true) or unlocked (false); any other is as the map and each game's scripts have it.
#[derive(Debug, Default)]
pub struct Locks {
    all: BTreeMap<(i32, u64), bool>,
}

impl Locks {
    /// None: as the map has it again. False: no such door, or no room for one more.
    pub fn set(&mut self, bucket: i32, id: u64, locked: Option<bool>) -> bool {
        let key = (bucket, id);
        let Some(locked) = locked else {
            self.all.remove(&key);
            return id != 0;
        };
        if id == 0 || (self.all.len() >= MAX_LOCKS && !self.all.contains_key(&key)) {
            return false;
        }
        self.all.insert(key, locked);
        true
    }

    pub fn get(&self, bucket: i32, id: u64) -> Option<bool> {
        self.all.get(&(bucket, id)).copied()
    }

    pub fn of(&self, bucket: i32) -> Vec<(u64, Option<bool>)> {
        self.all.range((bucket, 0)..=(bucket, u64::MAX)).map(|(&(_, id), &l)| (id, Some(l))).collect()
    }
}

#[derive(Debug, Default)]
pub struct Doors {
    pub locks: Locks,
    /// By routing bucket and the door's number.
    all: BTreeMap<(i32, u64), Kept>,
    limits: BTreeMap<u16, Bucket>,
}

impl Doors {
    pub fn len(&self) -> usize {
        self.all.len()
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// Player `by`, at `at` in `bucket`, says how a door it moves stands.
    pub fn report(&mut self, by: u16, at: Option<[f32; 3]>, bucket: i32, d: Door, now: u64) -> Verdict {
        let took = self.limits.entry(by).or_insert_with(|| Bucket::new(BURST)).take(now, RATE, BURST);
        if !took || !at.is_some_and(|p| dist(p, d.pos) <= REACH_M) {
            return Verdict::Refused;
        }
        let key = (bucket, d.id);
        if self.locks.get(bucket, d.id) == Some(true) && !d.shut() {
            return Verdict::Theirs(Door { rest: true, ratio: 0.0, ..d });
        }
        if let Some(k) = self.all.get(&key) {
            if k.by != by && !k.d.rest && now.saturating_sub(k.at) < HOLD_MS {
                return Verdict::Theirs(k.d);
            }
        }
        if d.rest && d.shut() {
            self.all.remove(&key);
            return Verdict::Tell(d);
        }
        self.all.insert(key, Kept { d, by, at: now });
        if self.all.len() > MAX_DOORS {
            if let Some(k) = self.all.iter().min_by_key(|(_, k)| k.at).map(|(k, _)| *k) {
                self.all.remove(&k);
            }
        }
        Verdict::Tell(d)
    }

    /// A script locks a door, unlocks it, or (None) leaves it to the map. One that is locked is shut, for who comes later
    /// too. False: refused (`Locks::set`).
    pub fn lock(&mut self, bucket: i32, id: u64, locked: Option<bool>) -> bool {
        if !self.locks.set(bucket, id, locked) {
            return false;
        }
        if locked == Some(true) {
            self.all.remove(&(bucket, id));
        }
        true
    }

    /// The doors that stand open in a routing bucket, for who comes into it.
    pub fn of(&self, bucket: i32) -> Vec<Door> {
        self.all.range((bucket, 0)..=(bucket, u64::MAX)).map(|(_, k)| k.d).collect()
    }

    /// A player left: a door they were moving stays as it was last told. Each with its routing bucket.
    pub fn forget(&mut self, player: u16) -> Vec<(i32, Door)> {
        self.limits.remove(&player);
        let mut out = Vec::new();
        for ((bucket, _), k) in self.all.iter_mut().filter(|(_, k)| k.by == player && !k.d.rest) {
            k.d.rest = true;
            out.push((*bucket, k.d));
        }
        self.all.retain(|_, k| !(k.d.rest && k.d.shut()));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn door(id: u64, ratio: f32, rest: bool) -> Door {
        Door { id, pos: [5.0, 0.0, 0.0], rest, ratio }
    }
    const HERE: Option<[f32; 3]> = Some([0.0; 3]);

    #[test]
    fn one_player_at_a_time_and_only_open_ones_are_kept() {
        let mut m = Doors::default();
        assert_eq!(m.report(1, HERE, 0, door(9, 0.4, false), 100), Verdict::Tell(door(9, 0.4, false)));
        assert_eq!(m.report(2, HERE, 0, door(9, -0.2, false), 200), Verdict::Theirs(door(9, 0.4, false)));
        assert_eq!(m.report(2, HERE, 3, door(9, -0.2, false), 200), Verdict::Tell(door(9, -0.2, false)), "another world");
        assert_eq!(m.report(1, HERE, 0, door(9, 0.9, true), 300), Verdict::Tell(door(9, 0.9, true)));
        assert_eq!(m.of(0), [door(9, 0.9, true)]);
        assert_eq!(m.report(2, HERE, 0, door(9, 0.0, true), 400), Verdict::Tell(door(9, 0.0, true)), "at rest, anyone may move it");
        assert!(m.of(0).is_empty(), "a shut one is as the map has it");
        assert_eq!(m.forget(2), [(3, door(9, -0.2, true))]);
        assert_eq!((m.of(3), m.forget(2)), (vec![door(9, -0.2, true)], vec![]));
    }

    #[test]
    fn a_locked_door_stays_shut_in_its_bucket() {
        let mut m = Doors::default();
        m.report(1, HERE, 0, door(9, 0.8, true), 0);
        assert!(m.lock(0, 9, Some(true)));
        assert!(m.of(0).is_empty(), "it was open: locked, it is shut");
        assert_eq!(m.report(1, HERE, 0, door(9, 0.4, false), 100), Verdict::Theirs(door(9, 0.0, true)));
        assert_eq!(m.report(1, HERE, 0, door(9, 0.0, true), 200), Verdict::Tell(door(9, 0.0, true)), "it falls shut");
        assert_eq!(m.report(1, HERE, 5, door(9, 0.4, true), 300), Verdict::Tell(door(9, 0.4, true)), "another world");
        assert!(m.lock(0, 9, Some(false)) && m.lock(5, 9, Some(true)));
        assert_eq!((m.locks.of(0), m.locks.of(5), m.locks.of(1)), (vec![(9, Some(false))], vec![(9, Some(true))], vec![]));
        assert_eq!(m.report(1, HERE, 0, door(9, 0.4, true), 400), Verdict::Tell(door(9, 0.4, true)));
        assert!(m.lock(0, 9, None) && m.locks.get(0, 9).is_none());
        assert_eq!(m.of(0).len(), 1, "left to the map: open as it stood");
        assert!(!m.lock(0, 0, Some(true)) && !m.lock(0, 0, None));
        for id in 1..=2 * MAX_LOCKS as u64 {
            m.lock(3, id, Some(true));
        }
        assert_eq!(m.locks.of(3).len(), MAX_LOCKS - 1, "one is held in bucket 5");
        assert!(m.lock(3, 1, Some(false)) && !m.lock(3, u64::MAX, Some(true)), "full: only those it has");
    }

    #[test]
    fn what_is_refused() {
        let mut m = Doors::default();
        assert_eq!(m.report(1, None, 0, door(1, 0.5, true), 0), Verdict::Refused, "nobody knows where the player is");
        assert_eq!(m.report(1, Some([REACH_M + 6.0, 0.0, 0.0]), 0, door(1, 0.5, true), 0), Verdict::Refused);
        let took = (0..2 * BURST as usize).filter(|_| m.report(2, HERE, 0, door(1, 0.5, true), 0) != Verdict::Refused).count();
        assert!((BURST as usize - 2..=BURST as usize).contains(&took), "{took}");
        for i in 0..MAX_DOORS as u64 + 10 {
            m.report(3, HERE, 0, door(100 + i, 0.5, true), 100_000 + 100 * i);
        }
        assert_eq!(m.len(), MAX_DOORS);
        assert!(!m.of(0).iter().any(|d| d.id == 100), "the oldest go first");
    }
}
