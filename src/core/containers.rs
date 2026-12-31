//! Docker containers of a server. Their ports are reached at the address each container has
//! inside the server, so they need not be published.

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use super::ssh::{Connection, Error, sanitize};

/// Lists running containers. Reads nothing else about them: their settings hold passwords.
/// Falls back to sudo, if it needs no password, as Docker is often reserved for root.
/// Elsewhere than on Linux, containers live in a virtual machine and have no reachable address.
const LIST: &str = r#"
if [ "$(uname)" = Linux ] && command -v docker >/dev/null 2>&1; then
    docker='docker'
    docker ps -q >/dev/null 2>&1 || docker='sudo -n docker'
    ids=$($docker ps -q 2>/dev/null)
    [ -z "$ids" ] || $docker inspect --format 'container|{{.Name}}|{{.Config.Image}}|{{index .Config.Labels "coolify.projectName"}}|{{index .Config.Labels "coolify.resourceName"}}|{{index .Config.Labels "com.docker.compose.service"}}|{{range .NetworkSettings.Networks}}{{.IPAddress}},{{end}}|{{range $port, $_ := .Config.ExposedPorts}}{{$port}},{{end}}' $ids 2>/dev/null
fi
"#;
/// A restarted container may leave its address to another one, so it is not trusted for long.
const TRUST: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub struct Container {
    /// Its name, which stays the same when Coolify deploys a new version.
    pub key: String,
    pub title: String,
    pub detail: Option<String>,
    pub address: Ipv4Addr,
    pub ports: Vec<u16>,
}

/// The newest first.
pub async fn list(server: &Connection) -> Result<Vec<Container>, Error> {
    Ok(read(&server.run(LIST).await?))
}

/// Finds where containers are now.
#[derive(Default)]
pub struct Addresses(Mutex<Option<(Instant, Vec<Container>)>>);

impl Addresses {
    pub async fn find(&self, server: &Connection, key: &str) -> Option<Ipv4Addr> {
        let mut known = self.0.lock().await;
        if known.as_ref().is_none_or(|(when, _)| when.elapsed() > TRUST) {
            *known = Some((Instant::now(), list(server).await.ok()?));
        }
        let (_, containers) = known.as_ref()?;
        // While a new version is starting there are two.
        containers.iter().find(|c| c.key == key).map(|c| c.address)
    }
}

fn read(output: &str) -> Vec<Container> {
    output.lines().filter_map(read_line).collect()
}

fn read_line(line: &str) -> Option<Container> {
    let line = sanitize(line);
    let fields: Vec<&str> = line.split('|').collect();
    let ["container", name, image, project, resource, service, addresses, ports] = fields[..]
    else {
        return None;
    };
    let name = name.trim_start_matches('/');
    let key = without_time(name);
    // On the server's own network there is none; its ports are the server's.
    let address = addresses.split(',').find_map(|a| a.parse().ok())?;
    let title = match (resource, service) {
        ("", _) => key.to_string(),
        (_, "") => resource.to_string(),
        // Coolify calls the only service of an application like the container.
        _ if service == resource || service == name => resource.to_string(),
        _ => format!("{resource} / {service}"),
    };
    // Images built on the server are named by nothing but ids.
    let built = image
        .rsplit_once(':')
        .is_some_and(|(_, tag)| tag.len() == 40 && tag.chars().all(|c| c.is_ascii_hexdigit()));
    let detail: Vec<&str> =
        [project, if built { "" } else { image }].into_iter().filter(|t| !t.is_empty()).collect();
    let mut ports: Vec<u16> =
        ports.split(',').filter_map(|p| p.strip_suffix("/tcp")?.parse().ok()).collect();
    ports.sort();
    Some(Container {
        key: key.into(),
        title,
        detail: Some(detail.join(", ")).filter(|d| !d.is_empty()),
        address,
        ports,
    })
}

/// Removes the time of deployment that Coolify appends, as in `name-20261224T221553`.
fn without_time(name: &str) -> &str {
    let is_time = |text: &str| {
        text.len() == 15
            && text.char_indices().all(|(i, c)| if i == 8 { c == 'T' } else { c.is_ascii_digit() })
    };
    match name.rsplit_once('-') {
        Some((rest, time)) if is_time(time) => rest,
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_containers() {
        let commit = "b47319703cd37b78b11ae2f203dfc554826a6053";
        let output = format!(
            "LISTEN 0 1 *:22 *:*\n\
             container|/abc123|postgres:18|shop|shop-db|abc123|10.0.1.26,|5432/tcp,\n\
             container|/web-def-20261224T221553|def_web:{commit}|shop|shop-app|web|10.0.3.4,10.0.1.4,|8080/tcp,443/udp,80/tcp,\n\
             container|/web-def-20261223T101010|def_web:{commit}|shop|shop-app|web|10.0.3.9,|80/tcp,\n\
             container|/redis|redis:8||||172.17.0.2,|6379/tcp,\n\
             container|/hostnet|nginx||||,|80/tcp,\n\
             container|/off|busybox||||invalid IP,|80/tcp,\n"
        );
        let container = |key: &str, title: &str, detail: &str, address, ports: &[u16]| Container {
            key: key.into(),
            title: title.into(),
            detail: Some(detail.into()),
            address,
            ports: ports.into(),
        };
        let expected = [
            container("abc123", "shop-db", "shop, postgres:18", [10, 0, 1, 26].into(), &[5432]),
            container("web-def", "shop-app / web", "shop", [10, 0, 3, 4].into(), &[80, 8080]),
            container("web-def", "shop-app / web", "shop", [10, 0, 3, 9].into(), &[80]),
            container("redis", "redis", "redis:8", [172, 17, 0, 2].into(), &[6379]),
        ];
        assert_eq!(read(&output), expected);
    }
}
