//! Notices that this computer's network changed. A connection made from an
//! address that is gone only times out much later, so it is made again at once.
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::Duration;

/// How often to look: often in a call, which can't wait.
pub(super) fn every(in_call: bool) -> Duration {
    Duration::from_secs(if in_call { 2 } else { 20 })
}

/// Looks that must agree, so that a brief drop of the same network is left to
/// mend itself.
const AGREE: u32 = 2;

#[derive(Default)]
pub(super) struct Watch {
    /// The address the connection was made from.
    ours: Option<IpAddr>,
    gone: u32,
}

impl Watch {
    /// A connection was made just now.
    pub fn connected(&mut self) {
        self.began_from(route());
    }

    /// Whether the address in use is gone while there is a way out by another.
    pub fn changed(&mut self) -> bool {
        let Some(ours) = self.ours else { return false };
        self.look(is_here(ours), route())
    }

    fn began_from(&mut self, ours: Option<IpAddr>) {
        *self = Watch { ours, gone: 0 };
    }

    fn look(&mut self, here: bool, route: Option<IpAddr>) -> bool {
        if here || self.ours.is_none() {
            self.gone = 0;
            return false;
        }
        self.gone += 1;
        if self.gone < AGREE || route.is_none() {
            return false;
        }
        // Said once: the next connection starts again.
        self.ours = None;
        true
    }
}

/// The address this computer sends from. Nothing is sent to find out: the
/// destinations are ones set aside for examples.
fn route() -> Option<IpAddr> {
    let v4: SocketAddr = (Ipv4Addr::new(192, 0, 2, 1), 443).into();
    let v6: SocketAddr = (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1), 443).into();
    [v4, v6].into_iter().find_map(|to| {
        let any: IpAddr = match to {
            SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
        };
        let socket = UdpSocket::bind((any, 0)).ok()?;
        socket.connect(to).ok()?;
        let ours = socket.local_addr().ok()?.ip();
        (!ours.is_loopback() && !ours.is_unspecified()).then_some(ours)
    })
}

/// Whether one of this computer's networks still has the address.
fn is_here(address: IpAddr) -> bool {
    match UdpSocket::bind((address, 0)) {
        Ok(_) => true,
        // Any other trouble says nothing about the network.
        Err(e) => e.kind() != ErrorKind::AddrNotAvailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_address_gone_for_good_counts() {
        let (old, new) = (
            Ipv4Addr::new(10, 0, 0, 2).into(),
            Ipv4Addr::new(10, 1, 0, 9).into(),
        );
        let mut w = Watch::default();
        assert!(!w.look(false, Some(new)), "nothing is connected");
        w.began_from(Some(old));
        assert!(!w.look(true, Some(new)), "a second network came up");
        assert!(!w.look(false, None));
        assert!(!w.look(false, None), "nowhere to go yet");
        assert!(w.look(false, Some(new)));
        assert!(!w.look(false, Some(new)), "said once");

        w.began_from(Some(new));
        assert!(!w.look(false, Some(old)));
        assert!(!w.look(true, Some(new)), "it came back");
        assert!(!w.look(false, Some(old)));
        assert!(w.look(false, Some(old)));
    }

    #[test]
    fn an_address_that_is_not_ours_is_told_apart() {
        assert!(is_here(Ipv4Addr::LOCALHOST.into()));
        assert!(!is_here(Ipv4Addr::new(192, 0, 2, 55).into()));
    }
}
