//! End-to-end tests against in-process servers and the system's sshd.
//! They never touch the user's ~/.ssh or ssh-agent.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::{Algorithm, PrivateKey, known_hosts};
use russh::server::{self, Auth, Msg, Response};
use russh::{Channel, ChannelId, Disconnect, MethodKind, MethodSet};

use tokio::sync::Notify;

use super::connect::Services;
use super::session::Session;
use super::*;
use crate::core::gcloud::{Gcloud, Instance};
use crate::core::hosts::{Destination, Forward};
use crate::core::tunnel;
use crate::terminal::screen::{GridSize, Screen};

const SIZE: PtySize = PtySize { cols: 100, rows: 30, width_px: 800, height_px: 480 };

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("milliways-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Echo server accepting password "secret", or code "42" if `interactive`.
#[derive(Clone)]
pub(crate) struct Server {
    /// Ends connections during the login, like a server that shuts down.
    leaving: Arc<AtomicBool>,
    interactive: bool,
    /// Keep offering password login after a wrong one.
    retries: bool,
    /// Wants the code after the password.
    pub(crate) second_factor: bool,
    resizes: Arc<Mutex<Vec<(u32, u32)>>>,
    pub(crate) passwords: Arc<Mutex<Vec<String>>>,
    /// The channel to echo on, as opposed to tunnels.
    shell: Option<ChannelId>,
    /// Printed by any script.
    pub(crate) output: Arc<Mutex<String>>,
}

impl server::Handler for Server {
    type Error = russh::Error;

    async fn auth_none(&mut self, _: &str) -> Result<Auth, Self::Error> {
        if self.leaving.load(Ordering::SeqCst) {
            return Err(russh::Error::Disconnect);
        }
        let method =
            if self.interactive { MethodKind::KeyboardInteractive } else { MethodKind::Password };
        Ok(Auth::Reject {
            proceed_with_methods: Some(MethodSet::from(&[method][..])),
            partial_success: false,
        })
    }

    async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
        self.passwords.lock().unwrap().push(password.into());
        Ok(match password {
            "secret" if self.second_factor => Auth::Reject {
                proceed_with_methods: Some([MethodKind::KeyboardInteractive][..].into()),
                partial_success: true,
            },
            "secret" => Auth::Accept,
            _ if self.retries => Auth::Reject {
                proceed_with_methods: Some(MethodSet::from(&[MethodKind::Password][..])),
                partial_success: false,
            },
            _ => Auth::reject(),
        })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _: &str,
        _: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        Ok(match response.and_then(|mut r| r.next()) {
            None => Auth::Partial {
                name: "".into(),
                instructions: "".into(),
                prompts: vec![("Code: ".into(), false)].into(),
            },
            Some(code) if &code[..] == b"42" => Auth::Accept,
            Some(_) => Auth::reject(),
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.shell = Some(channel.id());
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let mut stream = tokio::net::TcpStream::connect((host, port as u16)).await?;
        reply.accept().await;
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut channel.into_stream()).await;
        });
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        _: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.shell = None;
        if self.leaving.load(Ordering::SeqCst) {
            return session.disconnect(Disconnect::ByApplication, "back soon", "en");
        }
        session.channel_success(channel)?;
        session.data(channel, self.output.lock().unwrap().clone().into_bytes())?;
        session.close(channel)
    }

    async fn window_change_request(
        &mut self,
        _: ChannelId,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.resizes.lock().unwrap().push((cols, rows));
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.shell == Some(channel) {
            session.data(channel, data.to_vec())?;
        }
        Ok(())
    }
}

pub(crate) async fn serve(server: Server) -> u16 {
    serve_with(server, vec![new_key(Algorithm::Ed25519)]).await
}

fn new_key(algorithm: Algorithm) -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), algorithm).unwrap()
}

async fn serve_with(server: Server, keys: Vec<PrivateKey>) -> u16 {
    let mut config = server::Config::default();
    config.keys = keys;
    config.auth_rejection_time = Duration::ZERO;
    let config = Arc::new(config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let running = server::run_stream(config.clone(), stream, server.clone()).await;
            tokio::spawn(async move {
                if let Ok(running) = running {
                    let _ = running.await;
                }
            });
        }
    });
    port
}

pub(crate) fn server(interactive: bool) -> Server {
    Server {
        leaving: Arc::default(),
        interactive,
        retries: true,
        second_factor: false,
        resizes: Arc::default(),
        passwords: Arc::default(),
        shell: None,
        output: Arc::default(),
    }
}

/// Settings read from an ssh config of the test's own.
pub(crate) struct TestServices {
    config: PathBuf,
    passwords: HashMap<String, String>,
    gcloud: Gcloud,
}

impl Services for TestServices {
    fn password(&self, host_id: &str) -> Lookup {
        let password = self.passwords.get(host_id).cloned().map(Zeroizing::new);
        Box::pin(std::future::ready(password))
    }
    fn gcloud(&self) -> Gcloud {
        self.gcloud.clone()
    }
    fn ssh_config(&self) -> Option<&Path> {
        Some(&self.config)
    }
}

fn services(dir: &TempDir, extra: &str) -> TestServices {
    let config = dir.file("ssh_config");
    let text = format!(
        "Host *\nUser tester\nIdentityAgent none\nIdentityFile {}\nUserKnownHostsFile {}\n{extra}\n",
        dir.file("id").display(),
        dir.file("known_hosts").display(),
    );
    std::fs::write(&config, text).unwrap();
    let gcloud = Gcloud::new(dir.file("gcloud"), dir.file(""), None);
    TestServices { config, passwords: HashMap::new(), gcloud }
}

pub(crate) fn plan(ports: &[u16]) -> Plan {
    let target =
        |port: &u16| Target { port: Some(*port), ..Address::Direct("127.0.0.1".into()).into() };
    Plan { addresses: ports.iter().map(target).collect(), ..Plan::default() }
}

/// Plays the UI: answers prompts from a script and collects output.
struct Client {
    session: Session,
    screen: Screen,
    answers: Vec<&'static str>,
    prompts: Vec<(String, bool)>,
    statuses: Vec<String>,
    connects: usize,
    /// When it was to connect again.
    waits: Vec<std::time::Instant>,
    offered: Option<(String, String)>,
}

impl Client {
    fn connect(plan: Plan, services: TestServices, answers: &[&'static str]) -> Self {
        Self {
            session: start(plan, Arc::new(services), SIZE),
            screen: Screen::new(GridSize { cols: 100, rows: 30 }),
            answers: answers.iter().rev().copied().collect(),
            prompts: vec![],
            statuses: vec![],
            connects: 0,
            waits: vec![],
            offered: None,
        }
    }

    fn answer(&mut self, event: LoginEvent) {
        match event {
            LoginEvent::Status(text) => self.statuses.push(text),
            LoginEvent::OfferToSave { host_id, password } => {
                self.offered = Some((host_id, password.to_string()))
            }
            LoginEvent::Step { step, through } => {
                self.statuses.push(format!("{step:?} {through:?}"))
            }
            LoginEvent::ExitNodeBusy { .. } => {}
            LoginEvent::Prompt { text, secret, reply, .. } => {
                self.prompts.push((text, secret));
                if let Some(answer) = self.answers.pop() {
                    let _ = reply.send(answer.into());
                }
            }
        }
    }

    /// Handles events until `done`; returns how the session closed, if it did.
    async fn until(&mut self, done: impl Fn(&Self) -> bool) -> Option<Result<(), String>> {
        let work = async {
            while !done(self) {
                match self.session.events.recv().await.expect("event stream ended") {
                    Event::Data(bytes) => drop(self.screen.feed(&bytes)),
                    Event::Login(event) => self.answer(event),
                    Event::Connected => self.connects += 1,
                    Event::Reconnecting { next, .. } => self.waits.extend(next),
                    Event::Closed(result) => return Some(result),
                }
            }
            None
        };
        tokio::time::timeout(Duration::from_secs(20), work).await.expect("test timed out")
    }

    async fn login(&mut self) {
        let before = self.connects;
        let closed = self.until(|c| c.connects > before).await;
        assert!(closed.is_none(), "{closed:?} {:?}", self.statuses);
    }

    async fn sees(&mut self, text: &str) {
        let closed = self.until(|c| c.screen.text().contains(text)).await;
        assert!(closed.is_none(), "{closed:?}");
    }

    async fn closed(&mut self) -> Result<(), String> {
        self.until(|_| false).await.unwrap()
    }

    fn input(&self, text: &str) {
        self.session.commands.send(Command::Input(text.into())).ok().unwrap();
    }
}

#[tokio::test]
async fn password_login_with_retry_echo_and_resize() {
    let dir = TempDir::new("password");
    let server = server(false);
    let resizes = server.resizes.clone();
    let port = serve(server).await;
    let answers = ["yes", "wrong", "secret"];
    let mut client = Client::connect(plan(&[port]), services(&dir, ""), &answers);
    client.login().await;
    let secrets: Vec<bool> = client.prompts.iter().map(|p| p.1).collect();
    assert_eq!(secrets, [false, true, true]);

    client.session.commands.send(Command::Resize(PtySize { cols: 42, ..SIZE })).ok().unwrap();
    client.input("ping");
    client.sees("ping").await;
    // Sent a little later, in case more follow.
    let resized = async {
        while resizes.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), resized).await.expect("not resized");
    assert_eq!(*resizes.lock().unwrap(), [(42, 30)]);

    // The host key was saved, so it is not asked about again.
    let mut again = Client::connect(plan(&[port]), services(&dir, ""), &["secret"]);
    again.login().await;
    assert_eq!(again.prompts.len(), 1);
}

#[tokio::test]
async fn saved_password_is_tried_once_then_asked() {
    let dir = TempDir::new("saved");
    let port = serve(server(false)).await;
    let saved = |password: &str| TestServices {
        passwords: HashMap::from([("h1".into(), password.into())]),
        ..services(&dir, "StrictHostKeyChecking no")
    };
    let plan = Plan { host_id: Some("h1".into()), ..plan(&[port]) };
    let mut client = Client::connect(plan.clone(), saved("secret"), &[]);
    client.login().await;
    assert!(client.prompts.is_empty() && client.offered.is_none());

    let mut client = Client::connect(plan, saved("outdated"), &["secret"]);
    client.login().await;
    assert_eq!(client.prompts.len(), 1);
    assert_eq!(client.offered, Some(("h1".into(), "secret".into())));
}

#[tokio::test]
async fn keyboard_interactive_login() {
    let dir = TempDir::new("interactive");
    let port = serve(server(true)).await;
    let mut client = Client::connect(plan(&[port]), services(&dir, ""), &["yes", "41", "42"]);
    client.login().await;
    assert_eq!(client.prompts[1], ("(127.0.0.1) Code: ".to_string(), true));
}

#[tokio::test]
async fn stops_asking_when_server_withdraws_password_login() {
    let dir = TempDir::new("withdrawn");
    let port = serve(Server { retries: false, ..server(false) }).await;
    let answers = ["yes", "wrong", "secret"];
    let mut client = Client::connect(plan(&[port]), services(&dir, ""), &answers);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("login refused"), "{error}");
    assert_eq!(client.prompts.len(), 2);
}

#[tokio::test]
async fn untrusted_host_key_stops_before_login() {
    let dir = TempDir::new("untrusted");
    let port = serve(server(false)).await;
    let mut client = Client::connect(plan(&[port]), services(&dir, ""), &["no"]);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("not trusted"), "{error}");
    assert_eq!(client.prompts.len(), 1);
    assert!(!dir.file("known_hosts").exists());
}

#[tokio::test]
async fn changed_host_key_needs_explicit_replacement() {
    let dir = TempDir::new("changed");
    let server = server(false);
    let passwords = server.passwords.clone();
    let port = serve(server).await;
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let file = dir.file("known_hosts");
    known_hosts::learn_known_hosts_path("127.0.0.1", port, other.public_key(), &file).unwrap();
    let recorded = std::fs::read(&file).unwrap();
    // Even with StrictHostKeyChecking off.
    let services = || services(&dir, "StrictHostKeyChecking no");
    let mut client = Client::connect(plan(&[port]), services(), &["yes"]);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("not accepted"), "{error}");
    assert_eq!(std::fs::read(&file).unwrap(), recorded);
    assert!(passwords.lock().unwrap().is_empty());

    let mut client = Client::connect(plan(&[port]), services(), &["replace", "secret"]);
    client.login().await;
    let mut client = Client::connect(plan(&[port]), services(), &["secret"]);
    client.login().await;
}

#[tokio::test]
async fn unreachable_address_falls_back_to_the_next() {
    let dir = TempDir::new("fallback");
    let port = serve(server(false)).await;
    // Accepts connections but never speaks.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = [1, silent.local_addr().unwrap().port(), port];
    let mut client = Client::connect(plan(&ports), services(&dir, ""), &["yes", "secret"]);
    client.login().await;
    assert_eq!(client.prompts.len(), 2);
}

#[tokio::test]
async fn stranger_at_the_first_address_gets_no_password() {
    let dir = TempDir::new("stranger");
    let (stranger, friend) = (server(false), server(false));
    let leaked = stranger.passwords.clone();
    let (stranger, friend) = (serve(stranger).await, serve(friend).await);
    let mut client = Client::connect(plan(&[friend]), services(&dir, ""), &["yes", "secret"]);
    client.login().await;
    let mut client = Client::connect(plan(&[stranger, friend]), services(&dir, ""), &["secret"]);
    client.login().await;
    assert!(client.statuses.iter().any(|s| s.contains("has changed")), "{:?}", client.statuses);
    assert_eq!(client.prompts.len(), 1);
    assert!(leaked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn connects_through_jump_hosts() {
    let dir = TempDir::new("jump");
    let (inner, outer) = (serve(server(false)).await, serve(server(false)).await);
    let answers = ["yes", "secret", "yes", "secret"];
    let through = Plan { jump: Some(Box::new(plan(&[outer]))), ..plan(&[inner]) };
    let mut client = Client::connect(through, services(&dir, ""), &answers);
    client.login().await;
    client.input("ping");
    client.sees("ping").await;

    // The same from ~/.ssh/config, where the hop must not apply to itself.
    let config = format!(
        "Host 127.0.0.1\nHost inner\nHostName 127.0.0.1\nPort {inner}\nProxyJump 127.0.0.1:{outer}"
    );
    let target = Target::parse("inner").unwrap();
    let mut client = Client::connect(target.into(), services(&dir, &config), &["secret", "secret"]);
    client.login().await;
    assert!(client.statuses.iter().any(|s| s.contains(&outer.to_string())));
}

/// A stand-in for `gcloud` that knows one machine, whose SSH server is at this port.
fn fake_gcloud(dir: &TempDir, status: &str, port: u16) {
    let script = format!(
        r#"#!/usr/bin/env bash
case "$*" in
*"instances describe web-1 --project=shop --zone=here"*)
    echo '{{"id":"42","status":"{status}"}}' ;;
*"project-info describe --project=shop"*)
    echo '{{"commonInstanceMetadata":{{"items":[{{"key":"enable-oslogin","value":"TRUE"}}]}}}}' ;;
*"os-login describe-profile"*)
    echo '{{"posixAccounts":[{{"username":"other"}},{{"username":"me_shop","primary":true}}]}}' ;;
*"start-iap-tunnel web-1 22 --listen-on-stdin --project=shop --zone=here"*)
    exec 3<>/dev/tcp/127.0.0.1/{port} || {{ echo "Error [4003: 'failed']" >&2; exit 1; }}
    # Ends with either side, as the real one does.
    exec 4<&0; cat <&3 & from=$!; cat <&4 >&3 & to=$!
    while kill -0 $from && kill -0 $to; do sleep 0.05; done 2>/dev/null
    kill $from $to 2>/dev/null ;;
*) echo "ERROR: (gcloud.x) unexpected: $*" >&2; exit 1 ;;
esac
"#
    );
    fake_program(dir, "gcloud", &script);
}

fn fake_program(dir: &TempDir, name: &str, script: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let file = dir.file(name);
    std::fs::write(&file, script).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn reaches_a_machine_through_gcloud() {
    let dir = TempDir::new("gcloud");
    let port = serve(server(false)).await;
    fake_gcloud(&dir, "RUNNING", port);
    let plan = || Plan::from(Target::parse("iap://shop/here/web-1").unwrap());
    let mut client = Client::connect(plan(), services(&dir, ""), &["yes", "secret"]);
    client.login().await;
    client.input("ping");
    client.sees("ping").await;
    assert_eq!(client.prompts[1].0, "Password for me_shop@web-1: ");
    let known = std::fs::read_to_string(dir.file("google_compute_known_hosts")).unwrap();
    assert!(known.trim_start().starts_with("compute.42 "), "{known}");
    assert!(!dir.file("known_hosts").exists());

    // The reason is found in what gcloud prints.
    fake_gcloud(&dir, "RUNNING", 1);
    let mut client = Client::connect(plan(), services(&dir, ""), &[]);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("web-1 (shop)") && error.contains("firewall"), "{error}");

    fake_gcloud(&dir, "TERMINATED", port);
    let mut client = Client::connect(plan(), services(&dir, ""), &[]);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("not running (terminated)"), "{error}");

    // Another address of the same host still works.
    let mut both = plan();
    both.addresses.push(super::tests::plan(&[port]).addresses.remove(0));
    let mut client = Client::connect(both, services(&dir, ""), &["yes", "secret"]);
    client.login().await;
}

/// A machine of Google Cloud that can be replaced by another one of the same name.
struct Machine {
    dir: TempDir,
    /// What was learned about the machine is shared, as in the app.
    gcloud: Gcloud,
}

impl Machine {
    fn new(name: &str, port: u16) -> Self {
        let dir = TempDir::new(name);
        fake_gcloud(&dir, "RUNNING", port);
        Self { gcloud: services(&dir, "").gcloud, dir }
    }

    fn make_anew(&self, port: u16) {
        fake_gcloud(&self.dir, "RUNNING", port);
        let script = std::fs::read_to_string(self.dir.file("gcloud")).unwrap();
        fake_program(&self.dir, "gcloud", &script.replace(r#""id":"42""#, r#""id":"43""#));
    }

    fn plan() -> Plan {
        Target::parse("iap://shop/here/web-1").unwrap().into()
    }

    fn connect(&self, plan: Plan, answers: &'static [&'static str]) -> Client {
        let services = TestServices { gcloud: self.gcloud.clone(), ..services(&self.dir, "") };
        Client::connect(plan, services, answers)
    }
}

#[tokio::test]
async fn a_machine_made_anew_is_not_taken_for_a_stranger() {
    let machine = Machine::new("anew", serve(server(false)).await);
    machine.connect(Machine::plan(), &["yes", "secret"]).login().await;

    machine.make_anew(serve(server(false)).await);
    let mut client = machine.connect(Machine::plan(), &["replace"]);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("created anew"), "{error}");
    assert!(client.prompts.is_empty());
    let mut client = machine.connect(Machine::plan(), &["yes", "secret"]);
    client.login().await;
    assert_eq!(client.prompts.len(), 2);
}

#[tokio::test]
async fn a_machine_made_anew_while_connected_is_not_trusted() {
    let proxy = Proxy::new(serve(server(false)).await).await;
    let machine = Machine::new("anew-connected", proxy.port);
    let mut client = machine.connect(Machine::plan(), &["yes", "secret"]);
    client.login().await;
    machine.make_anew(proxy.port);
    proxy.cut(serve(server(false)).await);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("not known") && error.contains("connect again"), "{error}");
}

#[tokio::test]
async fn a_machine_made_anew_is_found_behind_a_stranger() {
    let stranger = serve(server(false)).await;
    let machine = Machine::new("anew-stranger", serve(server(false)).await);
    // Looked up before it was replaced.
    machine.gcloud.login(&Instance::parse("iap://shop/here/web-1").unwrap(), None).await.unwrap();
    machine.make_anew(serve(server(false)).await);
    let gone = new_key(Algorithm::Ed25519);
    for (host, port, file) in
        [("127.0.0.1", stranger, "known_hosts"), ("compute.42", 22, "google_compute_known_hosts")]
    {
        let file = machine.dir.file(file);
        known_hosts::learn_known_hosts_path(host, port, gone.public_key(), &file).unwrap();
    }
    let mut both = plan(&[stranger]);
    both.addresses.extend(Machine::plan().addresses);
    let error = machine.connect(both, &["replace"]).closed().await.unwrap_err();
    assert!(error.contains("created anew"), "{error}");
}

#[tokio::test]
async fn keys_of_all_addresses_count_from_the_start() {
    let dir = TempDir::new("both-names");
    let known = new_key(Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 });
    let file = dir.file("known_hosts");
    // Left to itself, the client would rather use the other key.
    let keys = vec![new_key(Algorithm::Ed25519), known.clone()];
    let port = serve_with(server(false), keys).await;
    known_hosts::learn_known_hosts_path("localhost", port, known.public_key(), &file).unwrap();
    let mut plan = plan(&[port]);
    plan.addresses.push(Target::parse(&format!("localhost:{port}")).unwrap());
    let mut client = Client::connect(plan, services(&dir, ""), &["secret"]);
    client.login().await;
    assert_eq!(client.prompts.len(), 1, "{:?}", client.prompts);
}

#[tokio::test]
async fn asks_about_a_key_although_gcloud_hangs() {
    let dir = TempDir::new("hanging-gcloud");
    fake_program(&dir, "gcloud", "#!/bin/sh\nexec sleep 60\n");
    let mut plan = plan(&[serve(server(false)).await]);
    plan.addresses.push(Target::parse("iap://shop/here/web-1").unwrap());
    let mut client = Client::connect(plan, services(&dir, ""), &["yes", "secret"]);
    client.login().await;
}

#[tokio::test]
async fn replaces_a_key_only_where_it_is_recorded() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new("files");
    let port = serve(server(false)).await;
    let (old, own, shared) =
        (new_key(Algorithm::Ed25519), dir.file("known_hosts"), dir.file("shared"));
    std::fs::create_dir(&shared).unwrap();
    let shared_file = shared.join("known_hosts");
    let learn = |port, file: &Path| {
        known_hosts::learn_known_hosts_path("127.0.0.1", port, old.public_key(), file).unwrap();
    };
    learn(port, &own);
    learn(1, &shared_file);
    let lock =
        |mode| std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(mode)).unwrap();
    let services = || {
        let services = services(&dir, "");
        let text = std::fs::read_to_string(&services.config).unwrap();
        let files = format!("{} {}", own.display(), shared_file.display());
        std::fs::write(&services.config, text.replace(&own.display().to_string(), &files)).unwrap();
        services
    };
    lock(0o500);
    let mut client = Client::connect(plan(&[port]), services(), &["replace", "secret"]);
    client.login().await;

    lock(0o700);
    let port = serve(server(false)).await;
    learn(port, &shared_file);
    lock(0o500);
    let mut client = Client::connect(plan(&[port]), services(), &["replace"]);
    let error = client.closed().await.unwrap_err();
    lock(0o700);
    assert!(error.contains("cannot remove the old key") && error.contains("shared"), "{error}");
}

#[tokio::test]
async fn asks_no_passphrase_for_a_key_that_was_refused() {
    use russh::keys::agent::client::AgentClient;
    let dir = TempDir::new("ag");
    let Some((_sshd, port, services)) = openssh(&dir, "hunter2", "", "").await else { return };
    let socket = dir.file("a");
    let mut command = std::process::Command::new("ssh-agent");
    command.arg("-D").arg("-a").arg(&socket).stdout(Stdio::null());
    let _agent = Sshd(command.spawn().unwrap());
    let connected = async {
        loop {
            match AgentClient::connect_uds(&socket).await {
                Ok(agent) => return agent,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    };
    let mut agent = tokio::time::timeout(Duration::from_secs(20), connected).await.unwrap();
    let key = russh::keys::load_secret_key(dir.file("id"), Some("hunter2")).unwrap();
    agent.add_identity(&key, &[]).await.unwrap();
    let config = std::fs::read_to_string(&services.config).unwrap();
    let config =
        config.replace("IdentityAgent none", &format!("IdentityAgent {}", socket.display()));
    std::fs::write(&services.config, config).unwrap();
    // The server takes no key any more.
    std::fs::remove_file(dir.file("id.pub")).unwrap();
    let mut client = Client::connect(plan(&[port]), services, &["yes", "hunter2"]);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("refused") && client.prompts.len() == 1, "{error} {:?}", client.prompts);
}

#[tokio::test]
async fn follows_a_container_to_its_address() {
    use tokio::io::AsyncReadExt as _;
    let dir = TempDir::new("container");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            use tokio::io::AsyncWriteExt as _;
            listener.accept().await.unwrap().0.write_all(b"hi").await.unwrap();
        }
    });
    let server = server(false);
    *server.output.lock().unwrap() =
        format!("container|/db|db:1||||127.0.0.1,|{remote_port}/tcp,\n");
    let port = serve(server.clone()).await;
    let services = services(&dir, "StrictHostKeyChecking no");
    let tunnel::Tunnel { commands, mut events } = tunnel::start(plan(&[port]), Arc::new(services));
    let forward = |name: &str| Forward {
        local_port: free_port(),
        remote_host: Destination::Container(name.into()),
        remote_port,
        label: None,
    };
    commands.send(tunnel::Command::Find).ok().unwrap();
    let mut opened = HashMap::new();
    let mut found = None;
    while found.is_none() || opened.len() < 2 {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv()).await;
        match event.expect("test timed out").expect("event stream ended") {
            tunnel::Event::Login(LoginEvent::Prompt { reply, .. }) => {
                let _ = reply.send("secret".into());
            }
            tunnel::Event::Connected => {
                for name in ["db", "gone"] {
                    commands.send(tunnel::Command::Open(forward(name))).ok().unwrap();
                }
            }
            tunnel::Event::Found(list) => found = Some(list),
            tunnel::Event::Opened(forward, port) => {
                opened.insert(forward.container().unwrap().to_string(), port.unwrap());
            }
            _ => {}
        }
    }
    assert_eq!(found.unwrap()[0].host, Destination::Container("db".into()));
    let read = async |port: u16| {
        let mut text = String::new();
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let _ = stream.read_to_string(&mut text).await;
        text
    };
    assert_eq!(read(opened["db"]).await, "hi");
    assert_eq!(read(opened["gone"]).await, "");
}

#[tokio::test]
async fn a_tunnel_passes_on_why_the_server_hangs_up() {
    let dir = TempDir::new("hang-up");
    let server = server(false);
    let port = serve(server.clone()).await;
    let services = services(&dir, "StrictHostKeyChecking no");
    let tunnel::Tunnel { commands, mut events } = tunnel::start(plan(&[port]), Arc::new(services));
    let mut statuses = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv()).await;
        match event.expect("test timed out").expect("event stream ended") {
            tunnel::Event::Login(LoginEvent::Prompt { reply, .. }) => {
                let _ = reply.send("secret".into());
            }
            tunnel::Event::Login(LoginEvent::Status(text)) => statuses.push(text),
            tunnel::Event::Connected => {
                server.leaving.store(true, Ordering::SeqCst);
                commands.send(tunnel::Command::Find).ok().unwrap();
            }
            tunnel::Event::Lost { .. } => break,
            _ => {}
        }
    }
    assert!(statuses.iter().any(|s| s.contains("back soon")), "{statuses:?}");
}

/// Reaches a PostgreSQL container on a real machine, with the user's own gcloud and its key.
/// Changes nothing there and does not log in to the database. Needs MILLIWAYS_INSTANCE, such as
/// iap://project/zone/name, and MILLIWAYS_CONTAINER.
#[tokio::test]
#[ignore = "reaches a real machine, see docs/STATUS.md"]
async fn real_gcloud() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    struct Real;
    impl Services for Real {
        fn password(&self, _: &str) -> Lookup {
            Box::pin(std::future::ready(None))
        }
        fn gcloud(&self) -> Gcloud {
            Gcloud::find()
        }
        fn ssh_config(&self) -> Option<&Path> {
            None
        }
    }
    let target = Target::parse(&std::env::var("MILLIWAYS_INSTANCE").unwrap()).unwrap();
    let name = std::env::var("MILLIWAYS_CONTAINER").unwrap();
    let started = std::time::Instant::now();
    let tunnel::Tunnel { commands, mut events } = tunnel::start(target.into(), Arc::new(Real));
    commands.send(tunnel::Command::Find).ok().unwrap();
    let port = loop {
        let event = tokio::time::timeout(Duration::from_secs(40), events.recv()).await;
        match event.expect("test timed out").expect("event stream ended") {
            tunnel::Event::Login(LoginEvent::Status(text)) => println!("{text}"),
            tunnel::Event::Login(LoginEvent::Prompt { text, .. }) => panic!("asked: {text}"),
            tunnel::Event::Lost { reason, .. } => panic!("{reason}"),
            tunnel::Event::Connected => println!("connected after {:?}", started.elapsed()),
            tunnel::Event::Found(list) => {
                println!("{} ports after {:?}", list.len(), started.elapsed());
                let host = Destination::Container(name.clone());
                let found = list.into_iter().find(|l| l.host == host).expect("no such container");
                println!("{:?} {:?}", found.program, found.detail);
                let forward = Forward {
                    local_port: free_port(),
                    remote_host: found.host,
                    remote_port: found.port,
                    label: None,
                };
                commands.send(tunnel::Command::Open(forward)).ok().unwrap();
            }
            tunnel::Event::Opened(_, port) => break port.unwrap(),
            _ => {}
        }
    };
    for _ in 0..2 {
        let asked = std::time::Instant::now();
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        // "Do you speak TLS?", answered by S or N before any login.
        stream.write_all(&[0, 0, 0, 8, 4, 210, 22, 47]).await.unwrap();
        let answer = stream.read_u8().await.unwrap();
        assert!(b"SN".contains(&answer));
        println!("PostgreSQL answers after {:?}", asked.elapsed());
    }
}

#[tokio::test]
async fn forwards_a_port_across_reconnects() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = TempDir::new("forward");
    let port = serve(server(false)).await;
    let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote_port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = echo.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = stream.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    let forward = Forward {
        local_port: free_port(),
        remote_host: Destination::Address("127.0.0.1".into()),
        remote_port,
        label: None,
    };
    let proxy = Proxy::new(port).await;
    let services = services(&dir, "StrictHostKeyChecking no");
    let tunnel::Tunnel { commands, mut events } =
        tunnel::start(plan(&[proxy.port]), Arc::new(services));
    let mut prompts = 0;
    let mut until = async |done: fn(&tunnel::Event) -> bool| {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), events.recv()).await;
            match event.expect("test timed out").expect("event stream ended") {
                tunnel::Event::Login(LoginEvent::Prompt { reply, .. }) => {
                    prompts += 1;
                    let _ = reply.send("secret".into());
                }
                event if done(&event) => return event,
                _ => {}
            }
        }
    };
    let check = async |port: u16| {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        stream.write_all(b"hello").await?;
        let mut answer = [0; 5];
        stream.read_exact(&mut answer).await?;
        assert_eq!(&answer, b"hello");
        std::io::Result::Ok(())
    };
    commands.send(tunnel::Command::Open(forward.clone())).ok().unwrap();
    until(|e| matches!(e, tunnel::Event::Connected)).await;
    check(forward.local_port).await.unwrap();

    // The connection drops: the port works again once it is back, without asking.
    proxy.cut(port);
    until(|e| matches!(e, tunnel::Event::Lost { retrying: true, .. })).await;
    until(|e| matches!(e, tunnel::Event::Connected)).await;
    check(forward.local_port).await.unwrap();

    // Switched off and on again, the port is the same.
    commands.send(tunnel::Command::Close(forward.clone())).ok().unwrap();
    commands.send(tunnel::Command::Open(forward.clone())).ok().unwrap();
    let opened = until(|e| matches!(e, tunnel::Event::Opened(..))).await;
    assert!(matches!(opened, tunnel::Event::Opened(_, Ok(port)) if port == forward.local_port));
    check(forward.local_port).await.unwrap();
    drop(commands);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(check(forward.local_port).await.is_err());
    assert_eq!(prompts, 1);
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

pub(crate) struct Sshd(Child);

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Another program may take the port first, so it is tried with several.
async fn start_sshd(program: &str, dir: &TempDir, server_config: &str) -> (Sshd, u16) {
    for _ in 0..5 {
        let port = free_port();
        let config = format!(
            "ListenAddress 127.0.0.1\nPort {port}\nHostKey {0}\nAuthorizedKeysFile {1}\n\
             StrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
             PidFile none\n{server_config}\n",
            dir.file("host").display(),
            dir.file("id.pub").display(),
        );
        std::fs::write(dir.file("config"), config).unwrap();
        let mut command = std::process::Command::new(program);
        command.args(["-D", "-f"]).arg(dir.file("config")).stderr(Stdio::null());
        let mut sshd = Sshd(command.spawn().unwrap());
        // It ends by itself if the port is taken.
        while sshd.0.try_wait().unwrap().is_none() {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return (sshd, port);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    panic!("{program} does not start");
}

/// Starts the system's sshd for the current user and a new key with this passphrase.
/// Returns its port and settings to log in with. Without an sshd it fails, or returns `None` if
/// MILLIWAYS_SKIP_SSHD is set.
pub(crate) async fn openssh(
    dir: &TempDir,
    passphrase: &str,
    server_config: &str,
    client_config: &str,
) -> Option<(Sshd, u16, TestServices)> {
    let mut usual = ["/usr/sbin/sshd", "/usr/bin/sshd"].into_iter();
    let Some(program) = usual.find(|p| Path::new(p).exists()) else {
        let skip = std::env::var_os("MILLIWAYS_SKIP_SSHD").is_some();
        assert!(skip, "no sshd is installed; set MILLIWAYS_SKIP_SSHD to go without these tests");
        return None;
    };
    for (name, passphrase) in [("host", ""), ("id", passphrase)] {
        let status = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", passphrase, "-f"])
            .arg(dir.file(name))
            .status()
            .unwrap();
        assert!(status.success());
    }
    let (sshd, port) = start_sshd(program, dir, server_config).await;
    let user = std::env::var("USER").unwrap();
    let services = services(dir, client_config);
    std::fs::write(
        dir.file("ssh_config"),
        std::fs::read_to_string(dir.file("ssh_config")).unwrap().replace("tester", &user),
    )
    .unwrap();
    Some((sshd, port, services))
}

#[tokio::test]
async fn real_openssh_with_encrypted_key() {
    let dir = TempDir::new("openssh");
    let Some((_sshd, port, services)) = openssh(&dir, "hunter2", "", "").await else { return };
    let mut client = Client::connect(plan(&[port]), services, &["yes", "hunter2"]);
    client.login().await;
    // `exec sh` avoids depending on the user's own shell setup.
    client.input("exec sh\r");
    client.input("echo size=$(stty size) term=$TERM sum=$((40+2))\r");
    client.sees("size=30 100 term=xterm-256color sum=42").await;

    // The server's process for this connection dies, as in a reboot.
    client.input("kill -9 $PPID\r");
    client.login().await;
    // It hangs up on the shell first.
    client.input("exec sh\r");
    client.input("echo back=$((40+3)); kill -HUP $$\r");
    client.sees("back=43").await;
    client.login().await;
    assert_eq!(client.prompts.len(), 2, "logged in again without asking");

    client.input("exec sh\r");
    client.input("exit\r");
    assert_eq!(client.closed().await, Ok(()));
}

#[tokio::test]
async fn a_paste_that_nobody_reads_does_not_stop_output() {
    let dir = TempDir::new("paste");
    let Some((_sshd, port, services)) = openssh(&dir, "hunter2", "", "").await else { return };
    let mut client = Client::connect(plan(&[port]), services, &["yes", "hunter2"]);
    client.login().await;
    client.input("exec sh\r");
    client.input("stty raw -echo; echo rea''dy; sleep 1; echo ali''ve; sleep 60\r");
    client.sees("ready").await;
    // More than the server takes without anyone reading it.
    client.input(&"x".repeat(8 << 20));
    client.sees("alive").await;
}

/// Leads to a server that can be changed, and can drop connections like a reboot does.
struct Proxy {
    port: u16,
    target: Arc<AtomicU16>,
    cut: Arc<Notify>,
}

impl Proxy {
    async fn new(target: u16) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (target, cut) = (Arc::new(AtomicU16::new(target)), Arc::new(Notify::new()));
        let this = Self { port, target: target.clone(), cut: cut.clone() };
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (target, cut) = (target.load(Ordering::SeqCst), cut.clone());
                tokio::spawn(async move {
                    let mut server =
                        tokio::net::TcpStream::connect(("127.0.0.1", target)).await.unwrap();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut stream, &mut server) => {}
                        _ = cut.notified() => {}
                    }
                });
            }
        });
        this
    }

    fn cut(&self, next: u16) {
        self.target.store(next, Ordering::SeqCst);
        self.cut.notify_waiters();
    }
}

#[tokio::test]
async fn reconnects_unless_the_host_key_changed() {
    let dir = TempDir::new("reconnect");
    let first = server(false);
    let passwords = first.passwords.clone();
    let port = serve(first).await;
    let proxy = Proxy::new(port).await;
    let plan = Plan { host_id: Some("h".into()), ..plan(&[proxy.port]) };
    let mut services = services(&dir, "");
    services.passwords.insert("h".into(), "stale".into());
    let mut client = Client::connect(plan, services, &["yes", "secret"]);
    client.login().await;
    proxy.cut(port);
    client.login().await;
    // The stale one from the keychain is not tried again.
    assert_eq!(*passwords.lock().unwrap(), ["stale", "secret", "secret"]);

    proxy.cut(serve(server(false)).await);
    let error = client.closed().await.unwrap_err();
    assert!(error.contains("has changed"), "{error}");
    assert_eq!(client.prompts.len(), 2);
}

#[tokio::test]
async fn password_followed_by_a_code() {
    let dir = TempDir::new("factors");
    let port = serve(Server { second_factor: true, ..server(false) }).await;
    let plan = Plan { host_id: Some("h".into()), ..plan(&[port]) };
    let mut client = Client::connect(plan, services(&dir, ""), &["yes", "secret", "42"]);
    client.login().await;
    assert_eq!(client.offered, Some(("h".into(), "secret".into())));
}

#[tokio::test]
async fn keeps_trying_while_the_server_shuts_down() {
    let dir = TempDir::new("leaving");
    let server = server(false);
    let leaving = server.leaving.clone();
    let port = serve(server).await;
    let proxy = Proxy::new(port).await;
    let mut client = Client::connect(plan(&[proxy.port]), services(&dir, ""), &["yes", "secret"]);
    client.login().await;
    leaving.store(true, Ordering::SeqCst);
    proxy.cut(port);
    let closed = client.until(|c| c.waits.len() == 3).await;
    assert!(closed.is_none(), "{closed:?}");
    // Not taken for a refusal, which would mean waiting for 15 s.
    assert!(client.waits[2] < std::time::Instant::now() + Duration::from_secs(5));
    leaving.store(false, Ordering::SeqCst);
    client.login().await;
    assert_eq!(client.prompts.len(), 2);
}

#[tokio::test]
async fn slows_down_when_every_shell_ends_at_once() {
    let dir = TempDir::new("flapping");
    let Some((_sshd, port, services)) = openssh(&dir, "", "ForceCommand exit 143", "").await else {
        return;
    };
    let mut client = Client::connect(plan(&[port]), services, &["yes"]);
    let closed = client.until(|c| c.waits.len() == 3).await;
    assert!(closed.is_none(), "{closed:?}");
    let last = client.waits[2] - client.waits[1];
    assert!(last >= Duration::from_secs(4), "{last:?}");
}

#[tokio::test]
async fn a_slow_gcloud_does_not_hold_up_other_addresses() {
    let dir = TempDir::new("slow-gcloud");
    let port = serve(server(false)).await;
    fake_program(&dir, "gcloud", "#!/bin/sh\nexec sleep 60\n");
    let mut plan = plan(&[port]);
    plan.addresses.push(Target::parse("iap://shop/here/web-1").unwrap());
    // Known, so nothing has to be compared with the key of the machine.
    let mut client =
        Client::connect(super::tests::plan(&[port]), services(&dir, ""), &["yes", "secret"]);
    client.login().await;
    let started = std::time::Instant::now();
    let mut client = Client::connect(plan, services(&dir, ""), &["secret"]);
    client.login().await;
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}

#[tokio::test]
async fn remembers_keys_it_accepts_without_asking() {
    let dir = TempDir::new("lenient");
    let port = serve(server(false)).await;
    let services = || services(&dir, "StrictHostKeyChecking no");
    let mut client = Client::connect(plan(&[port]), services(), &["secret"]);
    client.login().await;
    let known = std::fs::read_to_string(dir.file("known_hosts")).unwrap();
    assert!(known.contains(&format!("[127.0.0.1]:{port} ")), "{known}");
}
