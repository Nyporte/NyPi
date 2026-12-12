//! How many connections of machines the hub has not recognized yet it serves at once (decision
//! D134). Anyone who reaches `hub.listen` or the entry can open a connection and say nothing, or
//! ask to join and wait, so those are counted, in all and for each address: one address that keeps
//! opening them leaves room for the others. An admitted machine's link gives its place back the
//! moment its key is found in the register, so however many are linked take no room here.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

/// The most connections not recognized yet, in all.
pub(super) const IN_ALL: usize = 128;
/// The most of them from one address.
pub(super) const FROM_ONE: usize = 16;

#[derive(Default)]
pub(super) struct Door {
    here: Mutex<HashMap<String, usize>>,
}

/// A place for one connection, given back when this is dropped.
pub(super) struct Place {
    door: Arc<Door>,
    origin: String,
}

impl Door {
    /// A place for a connection `from` there, or why there is none.
    pub(super) fn enter(self: &Arc<Self>, from: &str) -> Result<Place, &'static str> {
        let origin = origin(from);
        let mut here = self.here.lock().unwrap();
        if here.get(&origin).is_some_and(|count| *count >= FROM_ONE) {
            return Err("too many connections of this address are waiting to say who they are");
        }
        if here.values().sum::<usize>() >= IN_ALL {
            return Err("too many connections are waiting to say who they are");
        }
        *here.entry(origin.clone()).or_default() += 1;
        Ok(Place { door: self.clone(), origin })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut here = self.door.here.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = here.get_mut(&self.origin) {
            *count -= 1;
            if *count == 0 {
                here.remove(&self.origin);
            }
        }
    }
}

/// What counts as one address: an IPv4 address, or the /64 an IPv6 one is in, since one machine
/// has all of it to choose from. The port is never part of it.
fn origin(from: &str) -> String {
    let address = from.parse::<SocketAddr>().map(|at| at.ip()).or_else(|_| from.parse::<IpAddr>());
    match address.map(|address| address.to_canonical()) {
        Ok(IpAddr::V4(address)) => address.to_string(),
        Ok(IpAddr::V6(address)) => address.segments()[..4].iter().map(|part| format!("{part:x}:")).collect(),
        // The relay's word for where it came from, when that is no address.
        Err(_) => from.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_address_never_takes_every_place_and_a_place_comes_back() {
        let door = Arc::new(Door::default());
        let mut places: Vec<Place> = (0..FROM_ONE).map(|n| door.enter(&format!("192.0.2.1:{n}")).unwrap()).collect();
        assert!(door.enter("192.0.2.1:99").is_err(), "by address, whatever the port");
        assert!(door.enter("[::ffff:192.0.2.1]:99").is_err(), "and however it is written");
        places.push(door.enter("192.0.2.2").unwrap());
        for host in 0..IN_ALL - FROM_ONE - 1 {
            places.push(door.enter(&format!("198.51.100.{host}:1")).unwrap());
        }
        assert!(door.enter("203.0.113.1:1").is_err(), "full");
        places.remove(0);
        places.push(door.enter("203.0.113.1:1").unwrap());
        places.clear();
        assert!(door.here.lock().unwrap().is_empty(), "nothing is kept of those who left");
        assert_eq!(origin("[2001:db8:1:2:3::4]:5"), origin("2001:db8:1:2::9"));
        assert_ne!(origin("2001:db8:1:2::9"), origin("2001:db8:1:3::9"));
    }
}
