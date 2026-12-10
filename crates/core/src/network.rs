use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use thiserror::Error;

pub fn ensure_local_peer(peer: SocketAddr) -> Result<(), NetworkError> {
    if peer.ip().is_loopback() {
        return Ok(());
    }

    let interfaces = if_addrs::get_if_addrs().map_err(NetworkError::EnumerateInterfaces)?;
    if interfaces.iter().any(|interface| match &interface.addr {
        if_addrs::IfAddr::V4(local) => match peer.ip() {
            IpAddr::V4(peer) => same_ipv4_subnet(local.ip, local.netmask, peer),
            IpAddr::V6(_) => false,
        },
        if_addrs::IfAddr::V6(local) => match peer.ip() {
            IpAddr::V6(peer) => same_ipv6_subnet(local.ip, local.netmask, peer),
            IpAddr::V4(_) => false,
        },
    }) {
        Ok(())
    } else {
        Err(NetworkError::OutsideLocalNetwork(peer.ip()))
    }
}

fn same_ipv4_subnet(local: Ipv4Addr, mask: Ipv4Addr, peer: Ipv4Addr) -> bool {
    let mask = u32::from(mask);
    u32::from(local) & mask == u32::from(peer) & mask
}

fn same_ipv6_subnet(local: Ipv6Addr, mask: Ipv6Addr, peer: Ipv6Addr) -> bool {
    let mask = u128::from(mask);
    u128::from(local) & mask == u128::from(peer) & mask
}

#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("connection from {0} is outside the local network")]
    OutsideLocalNetwork(IpAddr),
    #[error("could not enumerate local network interfaces: {0}")]
    EnumerateInterfaces(std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_subnet_comparison_uses_the_netmask() {
        let local = Ipv4Addr::new(192, 168, 1, 10);
        let mask = Ipv4Addr::new(255, 255, 255, 0);
        assert!(same_ipv4_subnet(
            local,
            mask,
            Ipv4Addr::new(192, 168, 1, 200)
        ));
        assert!(!same_ipv4_subnet(
            local,
            mask,
            Ipv4Addr::new(192, 168, 2, 10)
        ));
    }

    #[test]
    fn public_addressing_can_still_be_on_a_local_subnet() {
        assert!(same_ipv4_subnet(
            Ipv4Addr::new(203, 0, 113, 10),
            Ipv4Addr::new(255, 255, 255, 0),
            Ipv4Addr::new(203, 0, 113, 20)
        ));
    }

    #[test]
    fn ipv6_subnet_comparison_uses_the_netmask() {
        let local: Ipv6Addr = "fd00::1".parse().unwrap();
        let mask: Ipv6Addr = "ffff:ffff:ffff:ffff::".parse().unwrap();
        assert!(same_ipv6_subnet(local, mask, "fd00::2".parse().unwrap()));
        assert!(!same_ipv6_subnet(
            local,
            mask,
            "fd00:0:0:1::1".parse().unwrap()
        ));
    }
}
