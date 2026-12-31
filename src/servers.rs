//! How servers are named and described everywhere.

use crate::core::hosts::Host;
use crate::core::ssh::{Address, Plan};

/// An address as the user knows it: machines of Google Cloud by their name.
pub fn address_name(address: &str) -> String {
    Address::parse(address).map_or_else(|_| address.into(), |parsed| parsed.name().into())
}

/// One line about how a server is reached. `all` is for the name of the one it connects through.
pub fn describe(host: &Host, all: &[Host]) -> String {
    let first = host.addresses.first().map_or("", String::as_str);
    let parsed = Address::parse(first).ok();
    let mut text = match parsed.as_ref().and_then(Address::provider) {
        Some((service, project)) => format!("{service}, {project}"),
        None => {
            let user = host.user.as_ref().filter(|_| !first.contains('@'));
            let user = user.map_or(String::new(), |user| format!("{user}@"));
            format!("{user}{first}")
        }
    };
    if let Some(jump) = &host.jump
        && let Some(jump) = all.iter().find(|h| h.id == *jump)
    {
        text += &format!(", through {}", jump.name);
    }
    text
}

/// The same for a server that is not saved.
pub fn describe_plan(plan: &Plan) -> String {
    let Some(target) = plan.addresses.first() else { return String::new() };
    match target.address.provider() {
        Some((service, project)) => format!("{service}, {project}"),
        None => target.to_string(),
    }
}

/// Whether its name, group or any address contains the text, given in lower case.
pub fn matches(host: &Host, query: &str) -> bool {
    let user = host.user.as_deref().unwrap_or_default();
    let mut addresses = host.addresses.iter().map(|address| format!("{user}@{address}"));
    host.name.to_lowercase().contains(query)
        || host.group.as_ref().is_some_and(|group| group.to_lowercase().contains(query))
        || addresses.any(|address| address.to_lowercase().contains(query))
}

/// The exit node of the server that is dialed directly.
pub fn exit_node(plan: &Plan) -> Option<&String> {
    match &plan.jump {
        Some(jump) => exit_node(jump),
        None => plan.exit_node.as_ref(),
    }
}

/// Tells servers apart: the id of a saved one, or else the address, as names are not unique
/// among projects of Google Cloud.
pub fn key(plan: &Plan) -> String {
    let address = || plan.addresses.first().map(|target| target.to_string());
    plan.host_id.clone().or_else(address).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_the_way_to_a_server() {
        let web = Host {
            id: "w".into(),
            name: "web-1".into(),
            addresses: vec!["10.0.4.11".into(), "web-1.example.ts.net".into()],
            user: Some("deploy".into()),
            ..Host::default()
        };
        let db = Host {
            addresses: vec!["root@10.0.4.20:2222".into()],
            jump: Some("w".into()),
            ..web.clone()
        };
        let cloud = Host { addresses: vec!["iap://acme-shop/zone-a/api-1".into()], ..web.clone() };
        let all = [web.clone()];
        assert_eq!(describe(&web, &all), "deploy@10.0.4.11");
        assert_eq!(describe(&db, &all), "root@10.0.4.20:2222, through web-1");
        assert_eq!(describe(&db, &[]), "root@10.0.4.20:2222");
        assert_eq!(describe(&cloud, &all), "Google Cloud, acme-shop");
        assert!(matches(&web, "example.ts") && matches(&web, "deploy@") && !matches(&web, "db"));
    }
}
