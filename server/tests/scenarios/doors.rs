//! W7: a door of the map that a player opens, through the server over a bad network.
use std::collections::BTreeMap;

use super::{at, Conditions, World};
use vimp_proto::blob::{self, Door};
use vimp_proto::client::Client;

const KNOWS: u8 = blob::OBJECTS_TRUE_BROKEN | blob::OBJECTS_MOVES | blob::OBJECTS_DOORS;

fn door(ratio: f32, rest: bool) -> Door {
    Door { id: 0xE691_4B57_C8BF_A63C, pos: [2.0, 0.0, 0.0], rest, ratio }
}

/// The door as client `c` was told last: None before that, and once all were put back.
fn has(c: &Client) -> Option<Door> {
    c.blobs.iter().rev().find(|b| b.0 == blob::KIND_DOOR).and_then(|b| blob::read_door(&b.1))
}

fn stand(w: &mut World, xs: &[f32], ms: u64) {
    w.run(ms, |w| {
        for (i, x) in xs.iter().enumerate() {
            w.walk(i, at(*x));
        }
    });
}

fn join(w: &mut World, name: &str, flags: u8) -> usize {
    let i = w.add(name);
    w.cl[i].send_blob(blob::KIND_HELLO_OBJECTS, &[flags]);
    i
}

/// The locks client `c` holds after all it was told.
fn locks(c: &Client) -> BTreeMap<u64, bool> {
    let mut all = BTreeMap::new();
    for b in c.blobs.iter().filter(|b| b.0 == blob::KIND_DOOR_LOCK) {
        if b.1.is_empty() {
            all.clear();
        }
        for (id, locked) in blob::read_door_locks(&b.1).unwrap() {
            match locked {
                Some(l) => all.insert(id, l),
                None => all.remove(&id),
            };
        }
    }
    all
}

#[test]
fn a_door_a_script_locks_is_locked_for_everyone() {
    const LOCKS: u8 = KNOWS | blob::OBJECTS_DOOR_LOCKS;
    let id = door(0.0, true).id;
    for seed in 1..=6 {
        let mut w = World::new(Conditions::bad(0.30), seed);
        let a = join(&mut w, "Opens", LOCKS);
        let b = join(&mut w, "Near", LOCKS);
        let old = join(&mut w, "Old", KNOWS);
        let mut xs = vec![0.0, 10.0, 10.0];
        stand(&mut w, &xs, 3_000);
        w.cl[a].send_blob(blob::KIND_DOOR, &blob::door(&door(0.8, true)));
        stand(&mut w, &xs, 2_000);
        // One that stands open is locked; and more doors than one message holds.
        assert!(w.core.set_door_locked(0, id, Some(true)) && !w.core.set_door_locked(0, 0, Some(true)));
        for i in 1..=250 {
            assert!(w.core.set_door_locked(0, i, Some(i % 2 == 0)));
        }
        stand(&mut w, &xs, 3_000);
        let late = join(&mut w, "Late", LOCKS);
        xs.push(10.0);
        stand(&mut w, &xs, 4_000);
        for c in [a, b, late] {
            let l = locks(&w.cl[c]);
            assert_eq!((l.len(), l.get(&id), l.get(&3), l.get(&4)), (251, Some(&true), Some(&false), Some(&true)), "seed {seed}");
        }
        assert_eq!(has(&w.cl[late]), None, "seed {seed}: it is not open for who comes later");
        // A game in which it still opens is told that it is shut, and nobody else hears of it.
        let heard = w.cl[b].blobs.iter().filter(|x| x.0 == blob::KIND_DOOR).count();
        w.cl[a].send_blob(blob::KIND_DOOR, &blob::door(&door(0.6, false)));
        stand(&mut w, &xs, 2_000);
        assert_eq!(has(&w.cl[a]), Some(door(0.0, true)), "seed {seed}");
        assert_eq!(w.cl[b].blobs.iter().filter(|x| x.0 == blob::KIND_DOOR).count(), heard, "seed {seed}");
        // Another routing bucket has its own; back here it is locked again.
        let idb = w.id(b);
        w.core.set_player_routing_bucket(idb, 7);
        stand(&mut w, &xs, 2_000);
        assert!(locks(&w.cl[b]).is_empty(), "seed {seed}");
        w.core.set_player_routing_bucket(idb, 0);
        stand(&mut w, &xs, 3_000);
        assert_eq!(locks(&w.cl[b]).len(), 251, "seed {seed}");
        // Left to the map again.
        assert!(w.core.set_door_locked(0, id, None));
        stand(&mut w, &xs, 2_000);
        for c in [a, b, late] {
            assert_eq!(locks(&w.cl[c]).get(&id), None, "seed {seed}");
        }
        w.cl[a].send_blob(blob::KIND_DOOR, &blob::door(&door(0.6, true)));
        stand(&mut w, &xs, 2_000);
        assert_eq!(has(&w.cl[b]), Some(door(0.6, true)), "seed {seed}: and opens again");
        assert!(!w.cl[old].blobs.iter().any(|x| x.0 == blob::KIND_DOOR_LOCK), "seed {seed}: an older game is not told");
    }
}

#[test]
fn a_door_a_player_opens_is_open_for_everyone() {
    for seed in 1..=6 {
        let mut w = World::new(Conditions::bad(0.30), seed);
        let a = join(&mut w, "Opens", KNOWS);
        let b = join(&mut w, "Near", KNOWS);
        let old = join(&mut w, "Old", blob::OBJECTS_TRUE_BROKEN | blob::OBJECTS_MOVES);
        let mut xs = vec![0.0, 10.0, 10.0];
        stand(&mut w, &xs, 3_000);
        w.cl[a].send_blob(blob::KIND_DOOR, &blob::door(&door(0.3, false)));
        stand(&mut w, &xs, 300);
        w.cl[b].send_blob(blob::KIND_DOOR, &blob::door(&door(-0.5, false)));
        w.cl[a].send_blob(blob::KIND_DOOR, &blob::door(&door(0.8, true)));
        stand(&mut w, &xs, 3_000);
        let late = join(&mut w, "Late", KNOWS);
        xs.push(10.0);
        stand(&mut w, &xs, 3_000);
        // B's word came either while A moved it (refused) or after it stood (then it is B's): the same for everyone.
        let now = has(&w.cl[late]);
        assert!(now == Some(door(0.8, true)) || now == Some(door(-0.5, false)), "seed {seed}: who comes later: {now:?}");
        let idb = w.id(b);
        w.core.set_player_routing_bucket(idb, 7);
        stand(&mut w, &xs, 2_000);
        assert_eq!(has(&w.cl[b]), None, "seed {seed}: another routing bucket has its own");
        w.core.set_player_routing_bucket(idb, 0);
        stand(&mut w, &xs, 2_000);
        assert_eq!(has(&w.cl[b]), now, "seed {seed}: and as it is here");
        w.cl[a].send_blob(blob::KIND_DOOR, &blob::door(&door(0.0, true)));
        stand(&mut w, &xs, 2_000);
        assert_eq!((has(&w.cl[b]), has(&w.cl[late])), (Some(door(0.0, true)), Some(door(0.0, true))), "seed {seed}: shut");
        assert!(w.core.doors.is_empty());
        assert!(!w.cl[old].blobs.iter().any(|x| x.0 == blob::KIND_DOOR), "seed {seed}: an older game is not told");
    }
}
