use super::*;
use crate::core::hosts::{Host, Snippet};
use crate::core::secrets::tests::TestVault;

fn host(id: &str, updated_at: u64, name: &str) -> Host {
    Host { id: id.into(), name: name.into(), updated_at, ..Host::default() }
}

fn data(hosts: Vec<Host>) -> Data {
    Data { hosts, ..Data::default() }
}

/// Without the times that describe one computer's keychain.
fn content(vault: &Vault) -> Data {
    merge(Data::default(), vault.hosts().load().unwrap())
}

fn password(vault: &Vault, id: &str) -> Option<String> {
    vault.password(id).unwrap().map(|p| p.to_string())
}

fn password_time(vault: &Vault, id: &str) -> Option<u64> {
    let data = vault.hosts().load().unwrap();
    data.hosts.iter().find(|h| h.id == id).unwrap().password_updated_at
}

/// Saves a host with a password that changed at the given time.
fn put(vault: &Vault, host: Host, secret: &str, time: u64) {
    vault.write_password(&host.id, secret).unwrap();
    vault
        .hosts()
        .update(|d| d.hosts.push(Host { password_updated_at: Some(time), ..host }))
        .unwrap();
}

#[test]
fn merge_is_symmetric_idempotent_and_takes_the_newest() {
    let versions = [
        None,
        Some(host("x", 1, "a")),
        Some(host("x", 1, "b")),
        Some(Host { deleted: true, ..host("x", 1, "a") }),
        Some(host("x", 2, "a")),
        Some(Host { deleted: true, ..host("x", 2, "b") }),
    ];
    for (i, a) in versions.iter().enumerate() {
        for (j, b) in versions.iter().enumerate() {
            let a = data([a.clone(), Some(host("only-a", 1, ""))].into_iter().flatten().collect());
            let b = data([b.clone(), Some(host("only-b", 1, ""))].into_iter().flatten().collect());
            let merged = merge(a.clone(), b.clone());
            assert_eq!(merged, merge(b.clone(), a.clone()));
            assert_eq!(merged, merge(merged.clone(), b));
            assert_eq!(merged, merge(a, merged.clone()));
            // `versions` is in the order of precedence.
            let x = merged.hosts.iter().find(|h| h.id == "x");
            assert_eq!(x, versions[i.max(j)].as_ref());
            assert_eq!(merged.hosts.len(), 2 + x.iter().count());
        }
    }
}

#[test]
fn merge_covers_snippets_and_keeps_local_password_times() {
    let snippet = |time, command: &str| Snippet {
        id: "s".into(),
        command: command.into(),
        updated_at: time,
        ..Snippet::default()
    };
    let timed = |time, name, at| Host { password_updated_at: at, ..host("h", time, name) };
    let local = Data { snippets: vec![snippet(1, "old")], ..data(vec![timed(1, "old", Some(5))]) };
    let remote = Data { snippets: vec![snippet(2, "new")], ..data(vec![timed(2, "new", Some(9))]) };
    let merged = merge(local, remote.clone());
    assert_eq!(merged.snippets, [snippet(2, "new")]);
    assert_eq!(merged.hosts, [timed(2, "new", Some(5))]);
    assert_eq!(merge(Data::default(), remote).hosts, [timed(2, "new", None)]);
}

#[test]
fn a_used_port_does_not_win_over_an_edit() {
    let ports = |time, at, port: &str| Host {
        forwards: vec![Forward::parse(port).unwrap()],
        forwards_updated_at: at,
        ..host("h", time, &format!("edited at {time}"))
    };
    let check = |a: &Host, b: &Host, name: &str, port| {
        let (a, b) = (data(vec![a.clone()]), data(vec![b.clone()]));
        let merged = merge(a.clone(), b.clone());
        assert_eq!(merged, merge(b.clone(), a));
        assert_eq!(merged, merge(merged.clone(), b));
        assert_eq!((&*merged.hosts[0].name, merged.hosts[0].forwards[0].remote_port), (name, port));
    };
    check(&ports(10, Some(1), "80"), &ports(1, Some(11), "81"), "edited at 10", 81);
    // Saved before forwards had a time of their own.
    check(&ports(10, None, "80"), &ports(1, Some(2), "81"), "edited at 10", 81);
    check(&ports(10, None, "80"), &ports(1, None, "81"), "edited at 10", 80);
}

/// A listener on a free local port.
struct Listener {
    address: SocketAddr,
    events: mpsc::Receiver<Event>,
}

impl Listener {
    async fn start(vault: &Vault) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, events) = mpsc::channel(16);
        let vault = vault.clone();
        tokio::spawn(async move { serve(listener, &vault, &sender).await });
        Self { address, events }
    }

    async fn wait<T>(&mut self, pick: impl Fn(Event) -> Option<T>) -> T {
        let found = async {
            loop {
                let event = self.events.recv().await.expect("listener ended");
                if let Some(found) = pick(event) {
                    return found;
                }
            }
        };
        timeout(Duration::from_secs(10), found).await.expect("no such event")
    }

    async fn code(&mut self) -> String {
        self.wait(|e| if let Event::Code(code) = e { Some(code) } else { None }).await
    }

    async fn error(&mut self) -> String {
        self.wait(|e| if let Event::Error(e) = e { Some(e) } else { None }).await
    }

    async fn summary(&mut self) -> Summary {
        self.wait(|e| if let Event::Synced(s) = e { Some(s) } else { None }).await
    }
}

/// Lets `a` listen and `b` connect, with a code.
async fn pair(a: &Vault, b: &Vault) -> (Listener, Summary) {
    let mut listener = Listener::start(a).await;
    let code = listener.code().await;
    let summary = synced(connect(listener.address, Some(&code), b).await.unwrap());
    let theirs = listener.summary().await;
    assert_eq!((&theirs.here, &theirs.there), (&summary.there, &summary.here));
    (listener, summary)
}

fn synced(outcome: Outcome) -> Summary {
    match outcome {
        Outcome::Synced(summary) => summary,
        other => panic!("{other:?}"),
    }
}

fn wrong(code: &str) -> String {
    let number: u64 = code.parse().unwrap();
    format!("{:08}", (number + 1) % 100_000_000)
}

#[tokio::test]
async fn pairs_once_then_syncs_without_a_code() {
    let (a, b) = (TestVault::new(), TestVault::new());
    put(&a, host("only-a", 1, "a"), "pa", 10);
    put(&a, host("both", 5, "newer record"), "older password", 10);
    put(&b, host("both", 4, "older record"), "newer password", 20);
    put(&a, host("gone", 1, ""), "forgotten", 1);
    b.hosts().update(|d| d.hosts.push(Host { deleted: true, ..host("gone", 2, "") })).unwrap();
    b.hosts().save_snippet(Snippet::default()).unwrap();
    // Longer than one encrypted chunk.
    b.hosts().save_host(host("long", 0, &"x".repeat(200_000))).unwrap();

    assert!(matches!(
        connect(Listener::start(&a).await.address, None, &b).await.unwrap(),
        Outcome::NeedsCode
    ));

    let (listener, summary) = pair(&a, &b).await;
    assert_eq!(summary.here.hosts, Counts { added: 1, changed: 1, deleted: 0 });
    assert_eq!(summary.there.hosts, Counts { added: 1, changed: 0, deleted: 1 });
    assert_eq!(summary.there.snippets, Counts { added: 1, changed: 0, deleted: 0 });
    assert_eq!((summary.here.passwords, summary.there.passwords), (1, 1));
    assert_eq!(content(&a), content(&b));
    for vault in [&a, &b] {
        assert_eq!(password(vault, "only-a").as_deref(), Some("pa"));
        assert_eq!(password(vault, "both").as_deref(), Some("newer password"));
        assert_eq!(password_time(vault, "both"), Some(20));
        assert_eq!(password(vault, "gone"), None);
        assert_eq!(password_time(vault, "gone"), None);
    }

    let again = synced(connect(listener.address, None, &b).await.unwrap());
    assert_eq!(again, Summary { here: Changes::default(), there: Changes::default() });

    // The key works in the other direction as well.
    b.set_password("only-a", "changed").unwrap();
    let listener = Listener::start(&b).await;
    let back = synced(connect(listener.address, None, &a).await.unwrap());
    assert_eq!((back.here.passwords, back.there.passwords), (1, 0));
    assert_eq!(password(&a, "only-a").as_deref(), Some("changed"));
}

#[tokio::test]
async fn missing_passwords_delete_nothing() {
    let (a, b) = (TestVault::new(), TestVault::new());
    put(&a, host("h", 1, ""), "kept", 1);
    put(&b, host("h", 1, ""), "removed elsewhere", 5);
    b.remove_password("h").unwrap();
    pair(&a, &b).await;
    for vault in [&a, &b] {
        assert_eq!(password(vault, "h").as_deref(), Some("kept"));
        assert_eq!(password_time(vault, "h"), Some(1));
    }
}

#[tokio::test]
async fn syncs_hosts_without_a_keychain() {
    let (a, b) = (TestVault::new(), TestVault::without_keychain());
    put(&a, host("h", 1, ""), "kept", 1);
    let (listener, summary) = pair(&a, &b).await;
    assert!(summary.here.keychain_error.is_some());
    assert_eq!(summary.here.passwords, 0);
    assert_eq!(content(&a), content(&b));
    assert_eq!(password_time(&b, "h"), None);
    assert_eq!(password(&a, "h").as_deref(), Some("kept"));
    // Nowhere to keep the key, so it has to pair each time.
    let again = connect(listener.address, None, &b).await.unwrap();
    assert!(matches!(again, Outcome::NeedsCode));
}

#[tokio::test]
async fn third_wrong_code_replaces_the_code() {
    let (a, b) = (TestVault::new(), TestVault::new());
    b.hosts().save_host(host("secret", 0, "")).unwrap();
    let mut listener = Listener::start(&a).await;
    let code = listener.code().await;
    let malformed = connect(listener.address, Some("123"), &b).await.unwrap();
    assert!(matches!(malformed, Outcome::WrongCode));
    for _ in 0..MAX_WRONG_CODES {
        let outcome = connect(listener.address, Some(&wrong(&code)), &b).await.unwrap();
        assert!(matches!(outcome, Outcome::WrongCode));
    }
    let new = listener.code().await;
    assert_ne!(new, code);
    let old = connect(listener.address, Some(&code), &b).await.unwrap();
    assert!(matches!(old, Outcome::WrongCode));
    assert!(a.hosts().load().unwrap().hosts.is_empty());

    let spaced = format!("{} {}", &new[..4], &new[4..]);
    synced(connect(listener.address, Some(&spaced), &b).await.unwrap());
}

#[tokio::test]
async fn counts_guesses_that_hang_up() {
    let (a, b) = (TestVault::new(), TestVault::new());
    let mut listener = Listener::start(&a).await;
    let code = listener.code().await;
    for _ in 0..MAX_WRONG_CODES {
        let mut stream = TcpStream::connect(listener.address).await.unwrap();
        let (_, ours, theirs) = greet(&mut stream, AUTH_TIMEOUT, &b).await.unwrap();
        let (state, message) = Spake2::<Ed25519Group>::start_a(
            &SpakePassword::new(wrong(&code)),
            &identity("connecting", &ours),
            &identity("listening", &theirs),
        );
        let request = [&[USE_CODE], &message[..]].concat();
        write_frame(&mut stream, &request).await.unwrap();
        let reply = read_frame(&mut stream, MAX_HANDSHAKE_FRAME).await.unwrap();
        let secret = finish_spake(state, &reply[1..]).unwrap();
        let prologue = [&ours[..], &theirs, &request, &reply].concat();
        let mut noise = handshake(&prologue, &secret).unwrap().build_initiator().unwrap();
        let mut buffer = [0; MAX_HANDSHAKE_FRAME];
        let len = noise.write_message(&[], &mut buffer).unwrap();
        write_frame(&mut stream, &buffer[..len]).await.unwrap();
        // Closing resets the connection instead of ending it.
        stream.set_zero_linger().unwrap();
    }
    assert_ne!(listener.code().await, code);
}

#[tokio::test]
async fn pairs_again_after_one_side_loses_its_key() {
    let (a, b) = (TestVault::new(), TestVault::new());
    pair(&a, &b).await;
    let (id_a, id_b) = (device_id(&a).unwrap().to_string(), device_id(&b).unwrap().to_string());
    let other_key = Zeroizing::new([1; 32]);
    let losses: [&dyn Fn(); 3] = [
        &|| a.delete_pairing_key(&id_b).unwrap(),
        &|| b.delete_pairing_key(&id_a).unwrap(),
        &|| a.set_pairing_key(&id_b, &other_key).unwrap(),
    ];
    for lose in losses {
        lose();
        let listener = Listener::start(&a).await;
        let outcome = connect(listener.address, None, &b).await.unwrap();
        assert!(matches!(outcome, Outcome::NeedsCode));
        let (listener, _) = pair(&a, &b).await;
        synced(connect(listener.address, None, &b).await.unwrap());
    }
}

#[tokio::test]
async fn refuses_different_clocks() {
    let (a, b) = (TestVault::new(), TestVault::new());
    a.hosts().save_host(host("h", 0, "")).unwrap();
    let mut listener = Listener::start(&a).await;
    let code = listener.code().await;
    let stream = TcpStream::connect(listener.address).await.unwrap();
    let Admission::Joined(mut link) = join(stream, Some(&code), &b).await.unwrap() else {
        panic!("not admitted")
    };
    link.send(&(now() - 90_000)).await.unwrap();
    link.recv::<u64>().await.unwrap();
    assert!(link.recv::<Payload>().await.is_err());
    let error = listener.error().await;
    assert!(error.contains("differ by 90 s") || error.contains("differ by 89 s"), "{error}");
}

#[tokio::test]
async fn survives_garbage_and_other_versions() {
    let (a, b) = (TestVault::new(), TestVault::new());
    let mut listener = Listener::start(&a).await;
    let code = listener.code().await;
    let greeting = |version: u8| [&MAGIC[..], &[version], &[0; 16]].concat();
    let cases = [
        (b"GET / HTTP/1.1\r\n\r\n".to_vec(), "not Milliways"),
        (greeting(PROTOCOL + 1), "different versions"),
        ([greeting(PROTOCOL), vec![0xff; 100]].concat(), "too long"),
        ([greeting(PROTOCOL), vec![0, 1, 9]].concat(), "unexpected"),
        ([greeting(PROTOCOL), vec![0, 3, USE_CODE, 1, 2]].concat(), "invalid pairing"),
        (greeting(PROTOCOL)[..10].to_vec(), "closed"),
    ];
    for (bytes, expected) in cases {
        let mut stream = TcpStream::connect(listener.address).await.unwrap();
        stream.write_all(&bytes).await.unwrap();
        stream.shutdown().await.unwrap();
        let error = listener.error().await;
        assert!(error.contains(expected), "{error}");
    }
    synced(connect(listener.address, Some(&code), &b).await.unwrap());
}

#[tokio::test]
async fn stops_when_dropped() {
    let a = TestVault::new();
    let Listener { address, events } = Listener::start(&a).await;
    drop(events);
    let stopped = async {
        while TcpStream::connect(address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(10), stopped).await.unwrap();
}

/// One half of a sync between two computers, with throwaway data:
/// `MILLIWAYS_LISTEN=own-ip cargo test -- --ignored --nocapture between_computers`, then on the
/// other one the same with `MILLIWAYS_SYNC=ip MILLIWAYS_CODE=code`.
#[tokio::test]
#[ignore = "needs a second computer"]
async fn between_computers() {
    let vault = TestVault::new();
    if let Ok(ip) = std::env::var("MILLIWAYS_LISTEN") {
        put(&vault, host("a", 1, "from listener"), "secret a", 1);
        let mut events = listen(ip.parse().unwrap(), (*vault).clone());
        let mut synced = 0;
        while synced < 2 {
            match events.recv().await.unwrap() {
                Event::Code(code) => println!("code {code}"),
                Event::Synced(summary) => {
                    println!("{summary:?}");
                    synced += 1;
                }
                Event::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    } else {
        put(&vault, host("b", 1, "from other"), "secret b", 1);
        let ip = std::env::var("MILLIWAYS_SYNC").unwrap().parse().unwrap();
        let code = std::env::var("MILLIWAYS_CODE").unwrap();
        assert!(matches!(
            sync_with(ip, None, (*vault).clone()).await.unwrap(),
            Ok(Outcome::NeedsCode)
        ));
        for code in [Some(code), None] {
            let started = std::time::Instant::now();
            let result = sync_with(ip, code, (*vault).clone()).await.unwrap().unwrap();
            println!("{result:?} in {:?}", started.elapsed());
        }
    }
    assert_eq!(password(&vault, "a").as_deref(), Some("secret a"));
    assert_eq!(password(&vault, "b").as_deref(), Some("secret b"));
}
