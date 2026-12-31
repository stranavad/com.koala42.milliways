//! Logging in with every method OpenSSH would try.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use russh::AgentAuthError;
use russh::client::{AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{self, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh::{MethodKind, MethodSet};
use zeroize::Zeroizing;

use super::config::Resolved;
use super::connect::{Client, Services};
use super::{Error, LoginEvent, Question, Step as Progress, Ui};
use crate::core::tailscale::{Busy, ExitNodeGuard};

const PASSWORD_ATTEMPTS: usize = 3;
const MAX_FACTORS: usize = 4;

/// Remembers, for one pane, what it takes to log in again without the user.
#[derive(Default)]
pub struct Memory {
    /// Answers that worked, by question.
    answers: HashMap<String, Zeroizing<String>>,
    /// Logins (see `password_key`) that need something new each time, such as a code.
    one_time: HashSet<String>,
    /// Set after the first success: from then on, a login that needs new answers
    /// means the server is refusing us, not that the user should be asked.
    pub reconnecting: bool,
    /// Held across reconnects, so that the exit node does not flap.
    exit_node: Option<HeldExitNode>,
}

struct HeldExitNode(Option<ExitNodeGuard>);

impl Drop for HeldExitNode {
    fn drop(&mut self) {
        if let Some(guard) = self.0.take() {
            guard.release_in_background();
        }
    }
}

impl Memory {
    /// Call when giving up: others may need another one.
    pub fn release_exit_node(&mut self) {
        self.exit_node = None;
    }

    pub async fn use_exit_node(
        &mut self,
        node: &str,
        services: &dyn Services,
        ui: &Ui,
    ) -> Result<(), Error> {
        let nodes =
            services.exit_nodes().context("this server needs Tailscale for its exit node")?;
        ui.step(Progress::ExitNode(node.into())).await;
        let guard = match nodes.acquire(node).await {
            Ok(guard) => guard,
            Err(e) => {
                if let Some(Busy { wanted, used }) = e.downcast_ref::<Busy>().cloned() {
                    ui.send(LoginEvent::ExitNodeBusy { wanted, used }).await;
                }
                // Right after waking up Tailscale may still be offline, so this is worth retrying.
                return Err(Error::Unreachable(format!("{e:#}")));
            }
        };
        self.exit_node = Some(HeldExitNode(Some(guard)));
        Ok(())
    }
}

struct Login<'a> {
    session: &'a mut Handle<Client>,
    address: &'a Resolved,
    host_id: Option<&'a str>,
    services: &'a dyn Services,
    memory: &'a mut Memory,
    ui: &'a Ui,
    /// Methods the server still accepts.
    remaining: MethodSet,
    /// The remembered and the saved password, each worth one try.
    candidates: Vec<Zeroizing<String>>,
    /// The password sent last, unless it was refused.
    sent: Option<Password>,
    /// Keys the server does not take, so that they are not tried or asked about again.
    refused_keys: Vec<PublicKey>,
    /// The server refused something, so a lost connection means it is fed up.
    refused: bool,
}

struct Password {
    text: Zeroizing<String>,
    /// Typed just now, not saved or remembered.
    typed: bool,
}

enum Step {
    Done,
    Rejected,
    /// Accepted, but the server wants another method as well.
    Partial,
}

pub async fn authenticate(
    session: &mut Handle<Client>,
    address: &Resolved,
    host_id: Option<&str>,
    services: &dyn Services,
    memory: &mut Memory,
    ui: &Ui,
) -> Result<(), Error> {
    let mut login = Login {
        session,
        address,
        host_id,
        services,
        memory,
        ui,
        remaining: MethodSet::empty(),
        candidates: vec![],
        sent: None,
        refused_keys: vec![],
        refused: false,
    };
    match login.run().await {
        // Typically "too many authentication failures". Not to be repeated quickly.
        Err(Error::Unreachable(e)) if login.refused => {
            Err(Error::Rejected(format!("the server ended the login: {e}")))
        }
        result => result,
    }
}

impl<'a> Login<'a> {
    async fn run(&mut self) -> Result<(), Error> {
        // Also the standard way to learn which methods the server offers.
        let result = self.session.authenticate_none(&self.address.user).await?;
        if let Step::Done = self.record(result) {
            return Ok(());
        }
        self.refused = false;
        // How russh reports that the connection ended, as when the server is shutting down.
        if self.remaining.is_empty() && self.session.is_closed() {
            return Err(russh::Error::Disconnect.into());
        }
        let mut searched = false;
        // Servers may want several methods, one after another.
        for _ in 0..MAX_FACTORS {
            let mut step = Step::Rejected;
            if self.allows(MethodKind::PublicKey) {
                step = self.public_key().await?;
            }
            let passwords = [MethodKind::KeyboardInteractive, MethodKind::Password];
            if matches!(step, Step::Rejected) && passwords.iter().any(|m| self.allows(*m)) {
                if !searched {
                    searched = true;
                    self.find_passwords().await;
                }
                if self.allows(MethodKind::KeyboardInteractive) {
                    step = self.keyboard_interactive().await?;
                }
                if matches!(step, Step::Rejected) {
                    step = self.password().await?;
                }
            }
            if !matches!(step, Step::Rejected) {
                self.keep_password().await;
            }
            match step {
                Step::Done => return Ok(()),
                Step::Partial => {}
                Step::Rejected => break,
            }
        }
        let left: Vec<_> = self.remaining.iter().map(|m| <&str>::from(m).to_string()).collect();
        Err(Error::Rejected(format!("login refused (server accepts: {})", left.join(", "))))
    }

    async fn password(&mut self) -> Result<Step, Error> {
        for _ in 0..PASSWORD_ATTEMPTS + self.candidates.len() {
            if !self.allows(MethodKind::Password) {
                break;
            }
            let prompt =
                format!("Password for {}@{}: ", self.address.user, self.address.address.name());
            let password = self.next_password(&prompt).await?;
            let result =
                self.session.authenticate_password(&self.address.user, password.as_str()).await?;
            match self.record(result) {
                Step::Rejected => self.ui.status("Wrong password.").await,
                step => return Ok(step),
            }
        }
        Ok(Step::Rejected)
    }

    fn record(&mut self, result: AuthResult) -> Step {
        match result {
            AuthResult::Success => Step::Done,
            AuthResult::Failure { remaining_methods, partial_success } => {
                self.remaining = remaining_methods;
                if partial_success {
                    return Step::Partial;
                }
                self.refused = true;
                self.sent = None;
                Step::Rejected
            }
        }
    }

    fn allows(&self, method: MethodKind) -> bool {
        self.remaining.contains(&method)
    }

    /// Asks for something that need not be asked again when reconnecting.
    async fn ask(
        &self,
        question: Question,
        text: &str,
        secret: bool,
    ) -> Result<Zeroizing<String>, Error> {
        if self.memory.reconnecting {
            return Err(Error::Rejected("the server refused the login that worked before".into()));
        }
        self.ui.ask(question, text, secret).await
    }

    fn password_key(&self) -> String {
        let Resolved { user, address, port, .. } = self.address;
        match self.host_id {
            Some(id) => format!("password {user} {id}"),
            None => format!("password {user} {address} {port}"),
        }
    }

    async fn find_passwords(&mut self) {
        let remembered = self.memory.answers.get(&self.password_key()).cloned();
        // When reconnecting, only what worked before is worth trying.
        let saved = match self.host_id {
            Some(id) if !self.memory.reconnecting => self.services.password(id).await,
            _ => None,
        };
        // Taken from the end.
        self.candidates = saved.into_iter().chain(remembered).collect();
        self.candidates.dedup();
    }

    async fn next_password(&mut self, prompt: &str) -> Result<Zeroizing<String>, Error> {
        let (text, typed) = match self.candidates.pop() {
            Some(password) => (password, false),
            None => {
                let login = format!("{}@{}", self.address.user, self.address.address.name());
                (
                    self.ask(
                        Question::Password { login, known: self.host_id.is_some() },
                        prompt,
                        true,
                    )
                    .await?,
                    true,
                )
            }
        };
        self.sent = Some(Password { text: text.clone(), typed });
        Ok(text)
    }

    /// Remembers the password that just worked, if there was one.
    async fn keep_password(&mut self) {
        let Some(Password { text, typed }) = self.sent.take() else { return };
        self.memory.answers.insert(self.password_key(), text.clone());
        if typed && let Some(id) = self.host_id {
            let host_id = id.to_string();
            self.ui.send(LoginEvent::OfferToSave { host_id, password: text }).await;
        }
    }

    /// Order: unencrypted key files, ssh-agent, then key files needing a passphrase.
    async fn public_key(&mut self) -> Result<Step, Error> {
        let rsa_hash = self.session.best_supported_rsa_hash().await?.flatten();
        let mut encrypted = Vec::new();
        let mut step = self.key_files(rsa_hash, &mut encrypted).await?;
        if let Step::Rejected = step {
            step = self.agent_keys(rsa_hash).await?;
        }
        if let Step::Rejected = step {
            step = self.encrypted_keys(encrypted, rsa_hash).await?;
        }
        Ok(step)
    }

    /// Adds those that need a passphrase to `encrypted`.
    async fn key_files(
        &mut self,
        rsa_hash: Option<HashAlg>,
        encrypted: &mut Vec<&'a Path>,
    ) -> Result<Step, Error> {
        for path in self.address.identities.iter().filter(|p| p.exists()) {
            if !self.allows(MethodKind::PublicKey) {
                break;
            }
            // Only names a key of the ssh-agent.
            if keys::load_public_key(path).is_ok() {
                continue;
            }
            match load_key(path, None).await? {
                Ok(key) => match self.try_key(key, rsa_hash).await? {
                    Step::Rejected => {}
                    step => return Ok(step),
                },
                Err(keys::Error::KeyIsEncrypted) => encrypted.push(path),
                Err(e) => {
                    self.ui.status(format!("Skipping key {}: {e}", path.display())).await;
                }
            }
        }
        Ok(Step::Rejected)
    }

    async fn agent_keys(&mut self, rsa_hash: Option<HashAlg>) -> Result<Step, Error> {
        let address = self.address;
        let Some(socket) = &address.agent else { return Ok(Step::Rejected) };
        let Ok(mut agent) = AgentClient::connect_uds(socket).await else {
            return Ok(Step::Rejected);
        };
        let wanted: Vec<_> = address.identities.iter().filter_map(|p| public_key_of(p)).collect();
        for identity in agent.request_identities().await.unwrap_or_default() {
            let AgentIdentity::PublicKey { key, .. } = identity else { continue };
            if !self.allows(MethodKind::PublicKey) {
                break;
            }
            let is_it = |other: &PublicKey| other.key_data() == key.key_data();
            if address.identities_only && !wanted.iter().any(is_it)
                || self.refused_keys.iter().any(is_it)
            {
                continue;
            }
            let hash = if key.algorithm().is_rsa() { rsa_hash } else { None };
            let result = self.session.authenticate_publickey_with(
                &address.user,
                key.clone(),
                hash,
                &mut agent,
            );
            match result.await {
                Ok(result) => match self.record(result) {
                    Step::Rejected => self.refused_keys.push(key),
                    step => return Ok(step),
                },
                Err(AgentAuthError::Send(_)) => return Err(russh::Error::SendError.into()),
                Err(e) => self.ui.status(format!("ssh-agent: {e}")).await,
            }
        }
        Ok(Step::Rejected)
    }

    async fn encrypted_keys(
        &mut self,
        paths: Vec<&Path>,
        rsa_hash: Option<HashAlg>,
    ) -> Result<Step, Error> {
        for path in paths {
            if !self.allows(MethodKind::PublicKey) {
                break;
            }
            let public = public_key_of(path);
            let is_it = |key: &PublicKey| {
                public.as_ref().is_some_and(|public| public.key_data() == key.key_data())
            };
            if self.refused_keys.iter().any(is_it) {
                continue;
            }
            let question = format!("passphrase {}", path.display());
            let remembered = self.memory.answers.get(&question).cloned();
            let passphrase = match remembered {
                Some(passphrase) => passphrase,
                // Not needed to log in last time.
                None if self.memory.reconnecting => continue,
                None => {
                    let prompt = format!("Passphrase for {} (empty to skip): ", path.display());
                    self.ask(Question::Text, &prompt, true).await?
                }
            };
            if passphrase.is_empty() {
                continue;
            }
            let key = match load_key(path, Some(passphrase.clone())).await? {
                Ok(key) => key,
                Err(e) => {
                    self.ui.status(format!("Cannot unlock key: {e}")).await;
                    continue;
                }
            };
            self.memory.answers.insert(question, passphrase);
            match self.try_key(key, rsa_hash).await? {
                Step::Rejected => {}
                step => return Ok(step),
            }
        }
        Ok(Step::Rejected)
    }

    async fn try_key(&mut self, key: PrivateKey, hash: Option<HashAlg>) -> Result<Step, Error> {
        let public = key.public_key().clone();
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        let result = self.session.authenticate_publickey(&self.address.user, key).await?;
        let step = self.record(result);
        if let Step::Rejected = step {
            self.refused_keys.push(public);
        }
        Ok(step)
    }

    async fn keyboard_interactive(&mut self) -> Result<Step, Error> {
        use KeyboardInteractiveAuthResponse as Response;
        for _ in 0..PASSWORD_ATTEMPTS + self.candidates.len() {
            let user = &self.address.user;
            let mut asked = false;
            let mut response =
                self.session.authenticate_keyboard_interactive_start(user, None).await?;
            loop {
                match response {
                    Response::Success => return Ok(Step::Done),
                    Response::Failure { remaining_methods, partial_success } => {
                        self.remaining = remaining_methods;
                        if partial_success {
                            return Ok(Step::Partial);
                        }
                        self.refused = true;
                        self.sent = None;
                        if asked {
                            self.ui.status("Login refused.").await;
                        }
                        break;
                    }
                    Response::InfoRequest { name, instructions, prompts } => {
                        for text in [name, instructions].iter().filter(|t| !t.trim().is_empty()) {
                            self.ui.status(text).await;
                        }
                        let is_password =
                            matches!(&prompts[..], [p] if !p.echo && asks_for_password(&p.prompt));
                        asked |= !prompts.is_empty();
                        let mut answers: Vec<Zeroizing<String>> = Vec::with_capacity(prompts.len());
                        for prompt in prompts {
                            // Name the host: the prompt text itself is server-controlled.
                            let text =
                                format!("({}) {}", self.address.address.name(), prompt.prompt);
                            answers.push(if is_password {
                                self.next_password(&text).await?
                            } else {
                                let login = self.password_key();
                                let answer = match self.memory.one_time.contains(&login) {
                                    true => {
                                        self.ui.ask(Question::Text, &text, !prompt.echo).await?
                                    }
                                    false => self.ask(Question::Text, &text, !prompt.echo).await?,
                                };
                                self.memory.one_time.insert(login);
                                answer
                            });
                        }
                        let answers = answers.iter().map(|a| a.to_string()).collect();
                        response =
                            self.session.authenticate_keyboard_interactive_respond(answers).await?;
                    }
                }
            }
            // Refused without a question, it would be again.
            if !asked || !self.allows(MethodKind::KeyboardInteractive) {
                break;
            }
        }
        Ok(Step::Rejected)
    }
}

/// On a thread of its own, as unlocking a key is slow on purpose.
async fn load_key(
    path: &Path,
    passphrase: Option<Zeroizing<String>>,
) -> Result<Result<PrivateKey, keys::Error>, Error> {
    let path = path.to_path_buf();
    let load = move || keys::load_secret_key(path, passphrase.as_ref().map(|p| p.as_str()));
    Ok(tokio::task::spawn_blocking(load).await.context("reading a key failed")?)
}

/// The public part of a key file, which may be all there is of it.
fn public_key_of(path: &Path) -> Option<PublicKey> {
    let mut beside = path.as_os_str().to_owned();
    beside.push(".pub");
    let public = [PathBuf::from(beside), path.into()]
        .into_iter()
        .find_map(|path| keys::load_public_key(path).ok());
    // It can be read without the passphrase.
    public.or_else(|| Some(PrivateKey::read_openssh_file(path).ok()?.public_key().clone()))
}

/// Whether a prompt wants the password of the login, rather than a new one to replace it.
fn asks_for_password(prompt: &str) -> bool {
    let prompt = prompt.to_lowercase();
    let mut words = prompt.split(|c: char| !c.is_alphanumeric());
    prompt.contains("password")
        && !words.any(|w| ["new", "retype", "again", "confirm"].contains(&w))
}

#[cfg(test)]
mod tests {
    use russh::keys::Algorithm;
    use russh::keys::ssh_key::LineEnding;

    use super::*;
    use crate::core::ssh::tests::TempDir;

    #[test]
    fn finds_the_public_part_of_a_key() {
        let dir = TempDir::new("public");
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let encrypted = key.encrypt(&mut rand::rng(), "secret").unwrap();
        let public = key.public_key();
        encrypted.write_openssh_file(dir.file("lone"), LineEnding::LF).unwrap();
        public.write_openssh_file(dir.file("named.pub")).unwrap();
        for name in ["lone", "named", "named.pub"] {
            let found = public_key_of(&dir.file(name)).expect(name);
            assert_eq!(found.key_data(), public.key_data(), "{name}");
        }
        assert!(public_key_of(&dir.file("missing")).is_none());
    }

    #[test]
    fn never_answers_with_the_old_password_when_a_new_one_is_wanted() {
        for prompt in ["Password: ", "me@newton's password: ", "(current) UNIX password: "] {
            assert!(asks_for_password(prompt), "{prompt}");
        }
        for prompt in ["New password: ", "Retype new password: ", "Password again:", "Code: "] {
            assert!(!asks_for_password(prompt), "{prompt}");
        }
    }
}
