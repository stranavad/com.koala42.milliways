//! Imports hosts from `~/.ssh/config`. The names come from reading the files, the
//! settings from `ssh -G`, so `Match`, patterns and defaults work as in OpenSSH.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};
use uuid::Uuid;

use crate::core::hosts::{Data, Host, HostStore};
use crate::core::ssh::{expand_home, expand_tokens};

/// Ids derive from this and the alias. Changing it would duplicate imported hosts.
const NAMESPACE: Uuid = Uuid::from_u128(0x6f0c_2d9e_51b7_4a38_9c64_e7a1_035d_b8f2);
/// Stands for a host the config does not mention, to learn the defaults.
const UNKNOWN_HOST: &str = "milliways-import-defaults";
const SYSTEM_DIR: &str = "/etc/ssh";
/// The same limit as in OpenSSH.
const MAX_INCLUDE_DEPTH: usize = 16;
/// Settings that a saved host has no place for.
const NOT_IMPORTED: [&str; 10] = [
    "CertificateFile",
    "DynamicForward",
    "HostKeyAlias",
    "IdentitiesOnly",
    "IdentityAgent",
    "LocalForward",
    "ProxyCommand",
    "RemoteCommand",
    "RemoteForward",
    "UserKnownHostsFile",
];

#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    /// Names of the new hosts.
    pub added: Vec<String>,
    /// Names already saved, or deleted by the user after an earlier import.
    pub skipped: Vec<String>,
    /// What could not be imported, one sentence each.
    pub warnings: Vec<String>,
}

/// Adds the hosts of `~/.ssh/config` to the store. Blocks while `ssh -G` runs for each.
/// `config` replaces both the user's and the system-wide file, as `ssh -F` does.
pub fn import(config: Option<&Path>, store: &HostStore) -> Result<Summary> {
    let ssh_dir = std::env::home_dir().context("no home directory")?.join(".ssh");
    let main = config.map_or_else(|| ssh_dir.join("config"), Path::to_path_buf);
    let text = read(&main).with_context(|| format!("reading {}", main.display()))?;
    let mut aliases = vec![];
    scan(&text, &main, &ssh_dir, 0, &mut aliases)?;
    if config.is_none() {
        // Only checked for commands: its names are not the user's.
        let system = Path::new(SYSTEM_DIR).join("ssh_config");
        if let Ok(text) = read(&system) {
            scan(&text, &system, Path::new(SYSTEM_DIR), 0, &mut vec![])?;
        }
    }
    let mut seen = HashSet::new();
    aliases.retain(|alias| seen.insert(alias.clone()));

    let defaults = Settings::resolve(config, UNKNOWN_HOST)?;
    let mut summary = Summary::default();
    let mut found = vec![];
    for alias in aliases {
        match Settings::resolve(config, &alias)
            .and_then(|settings| Candidate::new(&alias, &settings, &defaults))
        {
            Ok(candidate) => found.push(candidate),
            Err(e) => summary.warnings.push(format!("{alias} was not imported: {e:#}.")),
        }
    }
    store.update(|data| add(data, found, &defaults, &mut summary))?;
    Ok(summary)
}

fn read(path: &Path) -> std::io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

/// Collects names from `Host` lines. Fails on `Match exec`, because `ssh -G` would run
/// its command.
fn scan(
    text: &str,
    path: &Path,
    include_dir: &Path,
    depth: usize,
    aliases: &mut Vec<String>,
) -> Result<()> {
    if depth > MAX_INCLUDE_DEPTH {
        bail!("too many nested Include lines at {}", path.display());
    }
    for (number, line) in (1..).zip(text.lines()) {
        let (keyword, args) = split_line(line);
        let place = || format!("{} line {number}", path.display());
        match keyword.to_ascii_lowercase().as_str() {
            "host" => aliases.extend(args.into_iter().filter(|a| is_concrete(a))),
            "match" if runs_command(line) => {
                bail!("{} has \"Match exec\", which import does not support", place())
            }
            "include" => {
                for arg in args {
                    let pattern = include_pattern(&arg, include_dir).with_context(place)?;
                    let options = glob::MatchOptions {
                        require_literal_separator: true,
                        require_literal_leading_dot: true,
                        ..Default::default()
                    };
                    let files = glob::glob_with(&pattern, options).with_context(place)?;
                    for file in files.flatten() {
                        // ssh ignores missing and unreadable includes too.
                        if let Ok(text) = read(&file) {
                            scan(&text, &file, include_dir, depth + 1, aliases)?;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether a `Match` line may have an `exec` criterion. Rather says yes too often, so it ignores
/// comments and quoting: OpenSSH versions differ in where a comment may start.
fn runs_command(line: &str) -> bool {
    let is_separator = |c: char| c.is_whitespace() || matches!(c, '=' | '!' | '"' | '\'' | '\\');
    line.split(is_separator).any(|word| word.eq_ignore_ascii_case("exec"))
}

fn include_pattern(arg: &str, include_dir: &Path) -> Result<String> {
    // Ignoring these could miss a "Match exec".
    if arg.starts_with('~') && !arg.starts_with("~/") {
        bail!("Include {arg} names another user's folder, which import does not support");
    }
    if arg.contains('%') || arg.contains("${") {
        bail!("Include {arg} uses variables, which import does not support");
    }
    Ok(include_dir.join(expand_home(arg)).to_string_lossy().into_owned())
}

fn is_concrete(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && !name.contains(['*', '?', '!'])
}

/// Splits `Keyword arg "quoted arg"` or `Keyword=arg`, dropping comments.
fn split_line(line: &str) -> (&str, Vec<String>) {
    let line = line.trim();
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let (keyword, rest) = line.split_at(end);
    let rest = rest.trim_start();
    let mut chars = rest.strip_prefix('=').unwrap_or(rest).chars().peekable();
    let mut args = vec![];
    let mut word: Option<String> = None;
    let mut quote = None;
    while let Some(c) = chars.next() {
        match c {
            '\\' if matches!(chars.peek(), Some('"' | '\'' | '\\')) => {
                word.get_or_insert_default().extend(chars.next());
            }
            _ if quote == Some(c) => quote = None,
            _ if quote.is_some() => word.get_or_insert_default().push(c),
            '"' | '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            '#' if word.is_none() => break,
            _ if c.is_whitespace() => args.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    args.extend(word);
    (keyword, args)
}

/// Output of `ssh -G`: lowercase keywords with values, some of them repeated.
struct Settings(Vec<(String, String)>);

impl Settings {
    fn resolve(config: Option<&Path>, alias: &str) -> Result<Self> {
        let mut command = Command::new("ssh");
        if let Some(config) = config {
            command.arg("-F").arg(config);
        }
        let out = command
            .args(["-G", "--", alias])
            .stdin(Stdio::null())
            .output()
            .context("could not run ssh -G")?;
        if !out.status.success() {
            bail!("ssh -G failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let pairs = text.lines().filter_map(|line| line.split_once(' '));
        Ok(Self(pairs.map(|(k, v)| (k.to_string(), v.to_string())).collect()))
    }

    fn all<'a>(&'a self, key: &str) -> impl Iterator<Item = &'a str> {
        self.0.iter().filter(move |(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn get<'a>(&'a self, key: &str) -> Result<&'a str> {
        self.all(key).next().with_context(|| format!("ssh -G printed no {key}"))
    }

    fn port(&self) -> Result<u16> {
        self.get("port")?.parse().context("invalid port")
    }
}

/// A host to import, before its jump host is looked up among the others.
struct Candidate {
    host: Host,
    /// Value of `ProxyJump`.
    jump: Option<String>,
    warnings: Vec<String>,
}

impl Candidate {
    fn new(alias: &str, settings: &Settings, defaults: &Settings) -> Result<Self> {
        let (address, user) = (settings.get("hostname")?, settings.get("user")?);
        if address.starts_with('-') {
            bail!("its address {address:?} is not valid");
        }
        let mut warnings = vec![];

        // Keys for all hosts come after the host's own. Without either, OpenSSH lists its usual
        // ones, any of which may also be set explicitly.
        let keys: Vec<_> = settings.all("identityfile").collect();
        let common: Vec<_> = defaults.all("identityfile").collect();
        let mut keys =
            keys.strip_suffix(&common[..]).unwrap_or(&keys).iter().filter(|key| **key != "none");
        let key = keys.next();
        if keys.next().is_some() {
            warnings.push(format!("{alias} has several key files; only the first is used."));
        }
        let identity = key.and_then(|key| expand_tokens(key, address, user));
        if let Some(key) = key.filter(|_| identity.is_none()) {
            warnings.push(format!("{alias}: key file {key} uses variables and was left out."));
        }

        let lost = NOT_IMPORTED.into_iter().filter(|name| {
            let key = name.to_ascii_lowercase();
            settings.all(&key).ne(defaults.all(&key))
        });
        let lost: Vec<&str> = lost.collect();
        if !lost.is_empty() {
            warnings.push(format!("{alias}: {} not imported.", lost.join(", ")));
        }

        let port = settings.port()?;
        let port = (port != defaults.port()?).then_some(port);
        let user = (user != defaults.get("user")?).then(|| user.to_string());
        // The same on another computer, but only for the same server: sync joins hosts by id.
        let origin = format!("{alias}\n{address}\n{user:?}\n{port:?}");
        let host = Host {
            id: Uuid::new_v5(&NAMESPACE, origin.as_bytes()).to_string(),
            name: alias.to_string(),
            addresses: vec![address.to_string()],
            port,
            user,
            identity: identity.map(|key| contract_home(&key)),
            // Never edited: importing on a second computer must not win over edits or
            // deletions made on the first one.
            updated_at: 0,
            ..Host::default()
        };
        let jump = settings.all("proxyjump").next().filter(|j| *j != "none").map(String::from);
        Ok(Self { host, jump, warnings })
    }
}

/// Writes paths in the home directory as `~/...`, valid on another computer too.
fn contract_home(path: &str) -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    match Path::new(path).strip_prefix(home) {
        Ok(rest) if Path::new(path).is_absolute() => Path::new("~").join(rest),
        _ => path.into(),
    }
}

/// Adds the candidates that are not in `data` yet and links their jump hosts.
fn add(data: &mut Data, found: Vec<Candidate>, defaults: &Settings, summary: &mut Summary) {
    let default_user = defaults.get("user").ok();
    let default_port = defaults.port().unwrap_or(22);
    let login = |h: &Host| {
        let user = h.user.as_deref().or(default_user).map(String::from);
        (user, h.port.unwrap_or(default_port))
    };
    let saved = data.visible_hosts();
    let deleted: HashSet<String> =
        data.hosts.iter().filter(|h| h.deleted).map(|h| h.id.clone()).collect();

    // Aliases of one server are all kept: they may differ in the key they use.
    let mut ids = HashMap::new();
    let mut new = vec![];
    for candidate in found {
        let host = &candidate.host;
        let same = saved.iter().find(|h| h.id == host.id).or_else(|| {
            saved.iter().find(|h| {
                h.name.eq_ignore_ascii_case(&host.name)
                    || login(h) == login(host)
                        && (h.identity == host.identity
                            || h.identity.is_none()
                            || host.identity.is_none())
                        && h.addresses.iter().any(|a| a.eq_ignore_ascii_case(&host.addresses[0]))
            })
        });
        if let Some(same) = same {
            ids.insert(host.name.clone(), same.id.clone());
            summary.skipped.push(host.name.clone());
        } else if deleted.contains(&host.id) {
            summary.skipped.push(host.name.clone());
        } else {
            ids.insert(host.name.clone(), host.id.clone());
            new.push(candidate);
        }
    }
    for Candidate { mut host, jump, warnings } in new {
        summary.warnings.extend(warnings);
        if let Some(jump) = jump {
            host.jump = ids.get(&jump).filter(|id| **id != host.id).cloned();
            if host.jump.is_none() {
                let name = &host.name;
                summary.warnings.push(format!("{name}: set its jump host ({jump}) by hand."));
            }
        }
        summary.added.push(host.name.clone());
        data.hosts.push(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder for one test with a config file and a host store.
    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str, config: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("milliways-import-{name}-{}", Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let fixture = Self(dir);
            fixture.write("config", config);
            fixture
        }

        fn write(&self, name: &str, text: &str) {
            fs::write(self.0.join(name), text.replace("DIR", self.0.to_str().unwrap())).unwrap();
        }

        fn store(&self) -> HostStore {
            HostStore::new(self.0.join("hosts.json"))
        }

        fn import(&self) -> Result<Summary> {
            import(Some(&self.0.join("config")), &self.store())
        }

        fn host(&self, name: &str) -> Host {
            let hosts = self.store().load().unwrap().visible_hosts();
            hosts.into_iter().find(|h| h.name == name).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn splits_lines() {
        let split = |line| {
            let (keyword, args) = split_line(line);
            (keyword.to_string(), args.join("|"))
        };
        let is = |keyword: &str, args: &str| (keyword.to_string(), args.to_string());
        assert_eq!(split("  Host a  b # c"), is("Host", "a|b"));
        assert_eq!(split("HOST = a"), is("HOST", "a"));
        assert_eq!(split("host=\"a b\" 'c'd#e"), is("host", "a b|cd#e"));
        assert_eq!(split(r#"Host a\"b \x"#), is("Host", r#"a"b|\x"#));
        assert_eq!(split("#Host a").0, "#Host");
        assert_eq!(split(""), is("", ""));
    }

    #[test]
    fn resolves_include_paths() {
        let dir = Path::new("/base");
        assert_eq!(include_pattern("conf.d/*", dir).unwrap(), "/base/conf.d/*");
        assert_eq!(include_pattern("/x/y", dir).unwrap(), "/x/y");
        let home = std::env::home_dir().unwrap();
        assert_eq!(include_pattern("~/y", dir).unwrap(), home.join("y").to_str().unwrap());
        for bad in ["~bob/config", "%d/config", "${HOME}/config"] {
            assert!(include_pattern(bad, dir).is_err(), "{bad}");
        }
    }

    #[test]
    fn imports_settings_that_differ_from_the_defaults() {
        let f = Fixture::new(
            "settings",
            "Include DIR/more-*\n\
             Host web www *.example !no -bad\n  HostName 192.0.2.1\n  Port 2222\n  User deploy\n\
             \x20 IdentityFile %d/.ssh/web\n  ProxyJump gate\n\
             Host plain\n\
             Host far\n  ProxyJump someone@elsewhere:22\n  ProxyCommand none\n\
             \x20 LocalForward 8080 localhost:80\n  IdentityFile /keys/%C\n\
             Host *\n  User common\n  Port 2200\n",
        );
        f.write("more-1", "host=gate\n  HostName gate.example\n");
        let summary = f.import().unwrap();
        assert_eq!(summary.added, ["gate", "web", "www", "plain", "far"]);
        assert_eq!(summary.skipped, [""; 0]);

        let web = f.host("web");
        assert_eq!(web.addresses, ["192.0.2.1"]);
        assert_eq!((web.port, web.user.as_deref()), (Some(2222), Some("deploy")));
        assert_eq!(web.identity, Some("~/.ssh/web".into()));
        assert_eq!(web.jump, Some(f.host("gate").id));
        assert_eq!(web.updated_at, 0);

        let plain = f.host("plain");
        assert_eq!((plain.port, plain.user, plain.identity), (None, None, None));

        assert_eq!((f.host("far").jump, f.host("far").identity), (None, None));
        let warnings = summary.warnings.join("\n");
        for part in ["someone@elsewhere", "LocalForward not imported", "/keys/%C"] {
            assert!(warnings.contains(part), "{part} not in {warnings}");
        }
        assert_eq!(summary.warnings.len(), 3, "{warnings}");
    }

    #[test]
    fn skips_saved_and_deleted_hosts() {
        let f = Fixture::new(
            "skips",
            "Host gone\nHost named\nHost same\n  HostName 192.0.2.7\n  User u\n\
             Host behind\n  ProxyJump same\nHost lost\n  ProxyJump gone\n",
        );
        f.import().unwrap();
        // The ids must never change.
        assert_eq!(f.host("gone").id, "69282b5f-3973-5e92-8256-68ca3962fd5e");
        for name in ["same", "named", "behind", "lost"] {
            let id = f.host(name).id;
            f.store().update(|data| data.hosts.retain(|h| h.id != id)).unwrap();
        }
        f.store().delete_host(&f.host("gone").id).unwrap();
        let manual = |name: &str, user: Option<&str>, addresses: &[&str]| {
            let addresses = addresses.iter().map(|a| a.to_string()).collect();
            let user = user.map(String::from);
            f.store().save_host(Host { name: name.into(), user, addresses, ..Host::default() })
        };
        manual("Named", None, &["other.example"]).unwrap();
        let same = manual("mine", Some("u"), &["mine.example", "192.0.2.7"]).unwrap();

        let summary = f.import().unwrap();
        assert_eq!(summary.skipped, ["gone", "named", "same"]);
        assert_eq!(summary.added, ["behind", "lost"]);
        assert_eq!(f.host("behind").jump, Some(same.id));
        assert_eq!(f.host("lost").jump, None);
        assert_eq!(summary.warnings.len(), 1, "{:?}", summary.warnings);

        assert_eq!(f.import().unwrap().added, [""; 0]);
    }

    #[test]
    fn never_runs_commands_from_the_config() {
        let f = Fixture::new("exec", "Include DIR/inc\nHost a\n");
        f.write("inc", "Match host b !EXEC=\"touch DIR/ran\"\n");
        let error = f.import().unwrap_err().to_string();
        assert!(error.contains("inc line 1") && error.contains("Match exec"), "{error}");
        assert!(!f.0.join("ran").exists() && !f.0.join("hosts.json").exists());
    }

    #[test]
    fn stops_at_include_loops() {
        let f = Fixture::new("loop", "Include DIR/config\n");
        assert!(f.import().unwrap_err().to_string().contains("nested"));
    }

    #[test]
    fn contracts_the_home_folder() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(contract_home(home.join(".ssh/k").to_str().unwrap()), Path::new("~/.ssh/k"));
        assert_eq!(contract_home("~/.ssh/k"), Path::new("~/.ssh/k"));
        assert_eq!(contract_home("/other/k"), Path::new("/other/k"));
    }

    #[test]
    fn recognizes_commands_in_match_lines() {
        for line in ["Match exec true", "Match !host #x exec \"true\"", "match !\"EXEC\"=true"] {
            assert!(runs_command(line), "{line}");
        }
        assert!(!runs_command("Match host exec-01 user executor"));
    }

    #[test]
    fn keeps_a_usual_key_that_is_set_explicitly() {
        let f = Fixture::new(
            "usual-key",
            "Host a\nIdentityFile ~/.ssh/id_ed25519\nIdentityFile ~/.ssh/backup\nHost b\n",
        );
        f.import().unwrap();
        let hosts = f.store().load().unwrap().hosts;
        let key = |name: &str| hosts.iter().find(|h| h.name == name).unwrap().identity.clone();
        assert_eq!(key("a"), Some("~/.ssh/id_ed25519".into()));
        assert_eq!(key("b"), None);
    }

    /// Reads the user's own configuration, but saves nothing outside the test's folder.
    #[test]
    #[ignore = "depends on this computer's ~/.ssh/config"]
    fn real_config() {
        println!("{:#?}", import(None, &Fixture::new("real", "").store()).unwrap());
    }
}
