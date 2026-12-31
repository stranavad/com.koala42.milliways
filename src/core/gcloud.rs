//! Google Cloud through the user's own `gcloud`: projects, their machines, and tunnels to them
//! through Identity-Aware Proxy (IAP).
//!
//! It only reads. In particular it never enables an API, starts a machine or registers a key,
//! which some commands of `gcloud`, such as `compute ssh`, do on their own.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, BufReader, ReadBuf,
};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

const SCHEME: &str = "iap://";
const TIMEOUT: Duration = Duration::from_secs(30);
/// Asking takes a second, and a machine is often opened several times in a row.
const REMEMBER: Duration = Duration::from_secs(300);

/// The reason why a project has no machines, rather than a failure.
#[derive(Debug, thiserror::Error)]
#[error("Compute Engine is not used in this project.")]
pub struct NotUsed;

/// A virtual machine, written as `iap://project/zone/name` where an address is expected.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Instance {
    pub project: String,
    pub zone: String,
    pub name: String,
}

impl Instance {
    pub fn is_address(text: &str) -> bool {
        text.starts_with(SCHEME)
    }

    pub fn parse(address: &str) -> Option<Self> {
        let parts: Vec<&str> = address.strip_prefix(SCHEME)?.split('/').collect();
        // Nothing that `gcloud` could take for an option.
        let valid = |part: &&str| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part.chars().all(|c| c.is_ascii_alphanumeric() || "-.:".contains(c))
        };
        match parts[..] {
            [project, zone, name] if parts.iter().all(valid) => {
                Some(Self { project: project.into(), zone: zone.into(), name: name.into() })
            }
            _ => None,
        }
    }
}

impl std::fmt::Display for Instance {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{SCHEME}{}/{}/{}", self.project, self.zone, self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    #[serde(rename = "projectId")]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    lifecycle_state: String,
}

/// An entry of a project's list.
#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    pub instance: Instance,
    /// As Google calls it, such as RUNNING or TERMINATED.
    pub status: String,
    pub ip: Option<String>,
}

impl Machine {
    pub fn is_running(&self) -> bool {
        self.status == "RUNNING"
    }
}

/// What it takes to log in to a machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    pub user: String,
    /// Under which `gcloud` records the machine's host key. A machine created again under the
    /// same name has another one.
    pub host_key_alias: String,
}

#[derive(Clone)]
pub struct Gcloud {
    cli: PathBuf,
    /// Folder of the keys and known hosts of `gcloud compute ssh`.
    pub ssh_dir: PathBuf,
    /// Socket of the ssh-agent, for a key with a passphrase.
    pub agent: Option<PathBuf>,
    logins: Arc<Mutex<HashMap<Instance, (Instant, Login)>>>,
}

impl Gcloud {
    pub fn new(cli: PathBuf, ssh_dir: PathBuf, agent: Option<PathBuf>) -> Self {
        Self { cli, ssh_dir, agent, logins: Arc::default() }
    }

    /// The installed one. Programs started from the Dock do not get the shell's `PATH`.
    pub fn find() -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let usual = [
            home.join("google-cloud-sdk/bin"),
            "/opt/homebrew/bin".into(),
            "/usr/local/bin".into(),
            "/opt/google-cloud-cli/bin".into(),
            "/opt/google-cloud-sdk/bin".into(),
            "/snap/bin".into(),
        ];
        let dirs = std::env::split_paths(&path).chain(usual);
        let cli = dirs.map(|dir| dir.join("gcloud")).find(|file| file.is_file());
        let agent = std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from);
        Self::new(cli.unwrap_or_else(|| "gcloud".into()), home.join(".ssh"), agent)
    }

    /// Projects the user can see, except those Google makes for every Apps Script.
    pub async fn projects(&self) -> Result<Vec<Project>> {
        let args = ["projects", "list", "--format=json(projectId,name,lifecycleState)"];
        let mut all: Vec<Project> = self.json(&args).await?;
        let is_script = |id: &str| {
            id.strip_prefix("sys-").is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
        };
        all.retain(|p| p.lifecycle_state == "ACTIVE" && !is_script(&p.id));
        all.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(all)
    }

    /// Machines of a project, running ones first.
    pub async fn machines(&self, project: &str) -> Result<Vec<Machine>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Entry {
            name: String,
            zone: String,
            status: String,
            #[serde(default)]
            network_interfaces: Vec<Interface>,
        }
        #[derive(Deserialize)]
        struct Interface {
            #[serde(rename = "networkIP")]
            ip: Option<String>,
        }
        let project_flag = format!("--project={project}");
        let format = "--format=json(name,zone.basename(),status,networkInterfaces[].networkIP)";
        let entries: Vec<Entry> =
            self.json(&["compute", "instances", "list", &project_flag, format]).await?;
        let mut machines: Vec<Machine> = entries
            .into_iter()
            .map(|entry| Machine {
                instance: Instance { project: project.into(), zone: entry.zone, name: entry.name },
                status: entry.status,
                ip: entry.network_interfaces.into_iter().find_map(|i| i.ip),
            })
            .collect();
        machines.sort_by_key(|m| (!m.is_running(), m.instance.name.clone()));
        Ok(machines)
    }

    /// How `gcloud compute ssh` would log in. `user` is what the user asked for, if anything.
    pub async fn login(&self, instance: &Instance, user: Option<&str>) -> Result<Login> {
        #[derive(Deserialize)]
        struct Details {
            id: String,
            status: String,
            #[serde(default)]
            metadata: Metadata,
        }
        let known = self.logins.lock().unwrap().get(instance).cloned();
        let mut login = match known {
            Some((when, login)) if when.elapsed() < REMEMBER => login,
            _ => {
                let Instance { project, zone, name } = instance;
                let (project, zone) = (format!("--project={project}"), format!("--zone={zone}"));
                // Only this setting: metadata may hold secrets.
                let format = "--format=json(id,status,metadata.items.filter(key:enable-oslogin))";
                let describe = ["compute", "instances", "describe", name, &project, &zone, format];
                let (details, profile) =
                    tokio::join!(self.json::<Details>(&describe), self.profile());
                let details = details?;
                if details.status != "RUNNING" {
                    bail!("{name} is not running ({})", details.status.to_lowercase());
                }
                let os_login = match details.metadata.os_login() {
                    Some(on) => on,
                    None => self.project_uses_os_login(&project).await,
                };
                let user = if os_login {
                    profile.context("reading your OS Login profile")?
                } else {
                    std::env::var("USER").context("your user name is unknown")?
                };
                let login = Login { user, host_key_alias: format!("compute.{}", details.id) };
                let entry = (Instant::now(), login.clone());
                self.logins.lock().unwrap().insert(instance.clone(), entry);
                login
            }
        };
        if let Some(user) = user {
            login.user = user.into();
        }
        Ok(login)
    }

    /// Forgets how to log in to a machine that may be another one by now.
    pub fn forget(&self, instance: &Instance) {
        self.logins.lock().unwrap().remove(instance);
    }

    /// The user's name on machines with OS Login.
    async fn profile(&self) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Profile {
            #[serde(default)]
            posix_accounts: Vec<Account>,
        }
        #[derive(Deserialize)]
        struct Account {
            username: String,
            #[serde(default)]
            primary: bool,
        }
        let args = ["compute", "os-login", "describe-profile", "--format=json(posixAccounts)"];
        let mut accounts = self.json::<Profile>(&args).await?.posix_accounts;
        accounts.sort_by_key(|account| !account.primary);
        accounts.into_iter().next().map(|a| a.username).context("it has no user name")
    }

    async fn project_uses_os_login(&self, project: &str) -> bool {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Details {
            #[serde(default)]
            common_instance_metadata: Metadata,
        }
        let format = "--format=json(commonInstanceMetadata.items.filter(key:enable-oslogin))";
        let args = ["compute", "project-info", "describe", project, format];
        let details = self.json::<Details>(&args);
        // Not everybody may read it; then it is not known to be on.
        details.await.ok().and_then(|d| d.common_instance_metadata.os_login()).unwrap_or(false)
    }

    /// Connects to the SSH server at a port of the machine.
    pub async fn dial(&self, instance: &Instance, port: u16) -> Result<Tunnel> {
        let Instance { project, zone, name } = instance;
        let mut command = self.command(&[
            "compute",
            "start-iap-tunnel",
            name,
            &port.to_string(),
            "--listen-on-stdin",
            &format!("--project={project}"),
            &format!("--zone={zone}"),
        ]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(not_started)?;
        let missing = || anyhow!("gcloud has no input or output");
        let input = child.stdin.take().ok_or_else(missing)?;
        let mut output = BufReader::new(child.stdout.take().ok_or_else(missing)?);
        let problems = tokio::spawn(read_problems(child.stderr.take().ok_or_else(missing)?));
        // The server speaks first, so there is a connection as soon as something arrives.
        let greeting = timeout(TIMEOUT, output.fill_buf()).await;
        if greeting.context("Google Cloud is not responding")?.is_ok_and(|text| !text.is_empty()) {
            return Ok(Tunnel { input, output, _child: child });
        }
        let text = timeout(Duration::from_secs(1), problems).await;
        let text = text.ok().and_then(Result::ok).unwrap_or_default();
        bail!("{}", explain(&text).unwrap_or_else(|| "the connection was closed".into()));
    }

    async fn json<T: DeserializeOwned>(&self, args: &[&str]) -> Result<T> {
        let mut command = self.command(args);
        command.stdin(Stdio::null());
        let output = timeout(TIMEOUT, command.output()).await;
        let output = output.context("Google Cloud is not responding")?.map_err(not_started)?;
        if !output.status.success() {
            let problem = String::from_utf8_lossy(&output.stderr);
            if is_not_used(&problem) {
                bail!(NotUsed);
            }
            bail!("{}", explain(&problem).unwrap_or_else(|| "gcloud failed".into()));
        }
        serde_json::from_slice(&output.stdout)
            .with_context(|| format!("unexpected output of gcloud {}", args[..2].join(" ")))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.cli);
        // Without the first, it could offer to change things and wait for an answer.
        command.args(args).args(["--quiet", "--verbosity=error"]).kill_on_drop(true);
        command
    }
}

fn not_started(e: io::Error) -> anyhow::Error {
    if e.kind() == ErrorKind::NotFound {
        return anyhow!("The gcloud command is not installed. See cloud.google.com/sdk");
    }
    anyhow!("could not run gcloud: {e}")
}

#[derive(Default, Deserialize)]
struct Metadata {
    #[serde(default)]
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    key: String,
    #[serde(default)]
    value: String,
}

impl Metadata {
    /// `None` leaves it to the project.
    fn os_login(&self) -> Option<bool> {
        let item = self.items.iter().find(|item| item.key == "enable-oslogin")?;
        Some(["true", "yes", "y", "1"].contains(&item.value.to_lowercase().as_str()))
    }
}

/// Keeps the beginning of what `gcloud` prints. Reads on in any case, or it would block.
async fn read_problems(mut stderr: ChildStderr) -> String {
    let mut text = Vec::new();
    let mut part = [0; 4096];
    while let Ok(n @ 1..) = stderr.read(&mut part).await {
        if text.len() < 1 << 16 {
            text.extend_from_slice(&part[..n]);
        }
    }
    String::from_utf8_lossy(&text).into_owned()
}

fn is_not_used(stderr: &str) -> bool {
    stderr.contains("SERVICE_DISABLED") || stderr.contains("has not been used in project")
}

/// Finds the reason in what `gcloud` printed, which may be a whole Python traceback.
fn explain(stderr: &str) -> Option<String> {
    let has = |texts: &[&str]| texts.iter().any(|text| stderr.contains(text));
    let known = if has(&["gcloud auth login", "Reauthentication", "invalid_grant"]) {
        "gcloud is not logged in. Run this in a terminal: gcloud auth login"
    } else if has(&["[4003:"]) {
        "nothing answers there; the SSH server may be down, or the firewall may not let in \
         Google's IAP (35.235.240.0/20)"
    } else if has(&["[4033:"]) {
        "you lack the permission to use IAP tunnels to it (IAP-secured Tunnel User)"
    } else if has(&["[4047:"]) {
        "it does not exist or is not running"
    } else {
        let last = stderr.lines().map(str::trim).rfind(|line| !line.is_empty())?;
        // ERROR: (gcloud.compute.instances.list) Some text
        let text = last.strip_prefix("ERROR: ").unwrap_or(last);
        let text = match text.split_once(") ") {
            Some((command, text)) if command.starts_with("(gcloud") => text,
            _ => text,
        };
        return Some(text.chars().take(300).collect());
    };
    Some(known.into())
}

/// A connection to a port of a machine. Dropping it ends `gcloud`.
pub struct Tunnel {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    _child: Child,
}

impl AsyncRead for Tunnel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.output).poll_read(cx, buffer)
    }
}

impl AsyncWrite for Tunnel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.input).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses() {
        let text = "iap://my-project/europe-west3-a/web-1";
        let instance = Instance::parse(text).unwrap();
        assert_eq!((&*instance.project, &*instance.name), ("my-project", "web-1"));
        assert_eq!(instance.to_string(), text);
        for bad in
            ["web-1", "iap://a/b", "iap://a/b/c/d", "iap://a/b/--c", "iap://a//c", "iap://a/b/c d"]
        {
            assert_eq!(Instance::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn explains_failures() {
        let of = |text: &str| explain(text).unwrap();
        let disabled = "ERROR: (gcloud.compute.instances.list) PERMISSION_DENIED: Compute Engine API \
                        has not been used in project x before\nreason: SERVICE_DISABLED";
        assert!(is_not_used(disabled));
        let trace = "  File \"iap.py\", line 441, in _Wait\n    raise X\nConnectionCreationError: \
                     Error while connecting [4003: 'failed to connect to backend'].";
        assert!(of(trace).contains("firewall"));
        assert_eq!(
            of("noise\nERROR: (gcloud.projects.list) Out of luck (really) today\n\n"),
            "Out of luck (really) today"
        );
        assert_eq!(explain("\n"), None);
    }

    #[test]
    fn reads_os_login_setting() {
        let read = |text: &str| serde_json::from_str::<Metadata>(text).unwrap().os_login();
        let on = r#"{"items":[{"key":"enable-oslogin-2fa","value":"FALSE"},{"key":"enable-oslogin","value":"TRUE"}]}"#;
        assert_eq!(read(on), Some(true));
        assert_eq!(read(r#"{"items":[{"key":"enable-oslogin","value":"false"}]}"#), Some(false));
        assert_eq!(read("{}"), None);
    }
}
