//! Resolve service names once, before starting any listed program.

use crate::{Log, SERVICES, Service};
use kest::{console, pci, startup, system};

/// A service name must fit on the startup page and cannot hide a grant
/// from init, the launcher or the shell.
fn valid(name: &str) -> bool {
    !name.is_empty()
        && system::pack(name).is_some()
        && !name.contains(['\0', ',', '='])
        && !name.contains(char::is_whitespace)
        && !matches!(
            name,
            "space"
                | "budget"
                | "input"
                | console::NAME
                | startup::BUNDLE
                | startup::LISTEN
                | pci::NAME
                | system::NAME
        )
}

pub fn resolve(
    services: &mut [Option<Service>; SERVICES],
    peers: [Option<&str>; SERVICES],
    log: &Log,
) -> Option<()> {
    let names = services
        .each_ref()
        .map(|slot| slot.as_ref().map(|service| service.name));
    for (index, slot) in services.iter_mut().enumerate() {
        let Some(service) = slot else { continue };
        let name = service.name;
        if !valid(name) {
            log.line(format_args!("invalid service name `{name}`"));
            return None;
        }
        if names[..index].contains(&Some(name)) {
            log.line(format_args!("duplicate service name `{name}`"));
            return None;
        }
        let Some(list) = peers[index] else { continue };
        for peer in list.split(',') {
            if peer.is_empty() {
                log.line(format_args!("{name} has an empty dependency"));
                return None;
            }
            let Some(slot) = names.iter().position(|&other| other == Some(peer)) else {
                log.line(format_args!("{name} needs unknown service `{peer}`"));
                return None;
            };
            if service.peers[slot] {
                log.line(format_args!("{name} lists `{peer}` twice"));
                return None;
            }
            service.peers[slot] = true;
        }
    }

    // Mark services whose dependencies lead only to other marked
    // services. If a pass makes no progress, a cycle remains.
    let mut ready = names.map(|name| name.is_none());
    while !ready.iter().all(|&done| done) {
        let before = ready;
        for (index, slot) in services.iter().enumerate() {
            if let Some(service) = slot {
                ready[index] = (0..SERVICES).all(|i| !service.peers[i] || ready[i]);
            }
        }
        if ready == before {
            log.line(format_args!("cycle in service dependencies"));
            return None;
        }
    }
    Some(())
}
