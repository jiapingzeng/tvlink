//! Updates, against a web server on this PC.

use std::{
    collections::HashMap,
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
};

use ring::signature::{Ed25519KeyPair, KeyPair};
use tvlink_core::update::{Channel, Every, Found, MANIFEST, Preferences, Release, SIGNATURE, Source, Track, newer, sha256, to_hex};

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

struct Server {
    channel: Channel,
    files: Files,
    key: Ed25519KeyPair,
}

impl Server {
    fn new() -> Self {
        let key = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/dl", listener.local_addr().unwrap());
        let files = Files::default();
        let served = files.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (mut request, mut byte) = (Vec::new(), [0]);
                while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default().trim_start_matches("/dl/").to_owned();
                let file = served.lock().unwrap().get(&path).cloned();
                let (status, body) = file.map_or(("404 Not Found", vec![]), |f| ("200 OK", f));
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
            }
        });
        let channel = Channel { url, key: to_hex(key.public_key().as_ref()) };
        Self { channel, files, key }
    }

    fn put(&self, name: &str, data: impl Into<Vec<u8>>) {
        self.files.lock().unwrap().insert(name.into(), data.into());
    }

    fn publish(&self, version: &str, setup: &[u8]) -> Release {
        let release = Release {
            version: version.into(),
            file: "tvlink-setup.exe".into(),
            size: setup.len() as u64,
            sha256: sha256(setup),
        };
        let manifest = serde_json::to_vec(&release).unwrap();
        self.put(SIGNATURE, to_hex(self.key.sign(&manifest).as_ref()));
        self.put(MANIFEST, manifest);
        self.put(&release.file, setup);
        release
    }
}

fn message<T>(result: anyhow::Result<T>) -> String {
    format!("{:#}", result.err().expect("should have failed"))
}

#[test]
fn versions_compare_by_number() {
    assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.0"));
    assert!(!newer("0.3.0", "0.3.0") && !newer("0.2.9", "0.3.0"));
    assert!(!newer("junk", "0.1.0") && !newer("1.0", "0.1.0"));
}

#[test]
fn finds_downloads_and_verifies_a_newer_release() {
    let (server, dir) = (Server::new(), tempfile::tempdir().unwrap());
    let release = server.publish("0.4.0", &[9; 700_000]);
    assert_eq!(server.channel.check("0.3.0").unwrap(), Some(release.clone()));
    assert_eq!(server.channel.check("0.4.0").unwrap(), None);
    assert_eq!(server.channel.check("0.5.0").unwrap(), None, "never offers an older version");

    let mut last = 0;
    server.channel.download(&release, dir.path(), |p| last = p).unwrap();
    assert_eq!(last, 100);
    assert_eq!(server.channel.verify(dir.path()).unwrap(), (release, vec![9; 700_000]));
}

#[test]
fn refuses_a_manifest_someone_else_wrote() {
    let server = Server::new();
    server.publish("0.4.0", b"setup");
    let changed = String::from_utf8(server.files.lock().unwrap()[MANIFEST].clone()).unwrap().replace("0.4.0", "9.0.0");
    server.put(MANIFEST, changed);
    assert!(message(server.channel.check("0.3.0")).contains("not signed"));

    server.publish("0.4.0", b"setup");
    let other = Ed25519KeyPair::from_seed_unchecked(&[8; 32]).unwrap();
    let manifest = server.files.lock().unwrap()[MANIFEST].clone();
    server.put(SIGNATURE, to_hex(other.sign(&manifest).as_ref()));
    assert!(message(server.channel.check("0.3.0")).contains("not signed"));
}

#[test]
fn refuses_a_changed_setup() {
    let (server, dir) = (Server::new(), tempfile::tempdir().unwrap());
    let release = server.publish("0.4.0", b"genuine");
    for bad in [&b"tampere"[..], b"short", b"much too long"] {
        server.put(&release.file, bad);
        message(server.channel.download(&release, dir.path(), |_| ()));
        assert!(server.channel.verify(dir.path()).is_err(), "nothing usable is left behind");
    }
    // Swapped after the app checked it.
    server.put(&release.file, &b"genuine"[..]);
    server.channel.download(&release, dir.path(), |_| ()).unwrap();
    std::fs::write(dir.path().join("setup.exe"), b"tampere").unwrap();
    assert!(message(server.channel.verify(dir.path())).contains("damaged"));
}

#[test]
fn says_when_the_server_has_nothing() {
    assert!(message(Server::new().channel.check("0.3.0")).contains("cannot reach"));
}

fn source(stable: &Server, nightly: &Server) -> Source {
    Source { stable: stable.channel.url.clone(), nightly: nightly.channel.url.clone(), key: stable.channel.key.clone() }
}

fn offered(source: &Source, track: Track, current: &str) -> Option<(Track, String)> {
    source.check(track, current).unwrap().map(|f| (f.track, f.release.version))
}

#[test]
fn nightlies_lead_up_to_the_finished_version() {
    assert!(newer("0.3.1-nightly.202612231630", "0.3.0"));
    assert!(newer("0.3.1-nightly.202612240100", "0.3.1-nightly.202612231630"));
    assert!(newer("0.3.1", "0.3.1-nightly.202612240100"));
    assert!(!newer("0.3.0", "0.3.1-nightly.202612231630"), "leaving nightly never goes back a version");
}

#[test]
fn each_track_offers_its_own_releases() {
    let (stable, nightly) = (Server::new(), Server::new());
    let both = source(&stable, &nightly);
    let night = "0.4.1-nightly.202612231630";
    stable.publish("0.4.0", b"stable");
    // Nothing on nightly yet: stable still counts.
    assert_eq!(offered(&both, Track::Nightly, "0.3.0"), Some((Track::Stable, "0.4.0".into())));
    nightly.publish(night, b"nightly");
    assert_eq!(offered(&both, Track::Stable, "0.3.0"), Some((Track::Stable, "0.4.0".into())));
    assert_eq!(offered(&both, Track::Nightly, "0.3.0"), Some((Track::Nightly, night.into())));
    assert_eq!(offered(&both, Track::Stable, night), None);
    stable.publish("0.4.1", b"finished");
    assert_eq!(offered(&both, Track::Nightly, night), Some((Track::Stable, "0.4.1".into())));
    // A nightly must not reach people who did not ask for one.
    stable.publish(night, b"nightly");
    assert!(message(both.check(Track::Stable, "0.3.0")).contains("nightly version"));
}

#[test]
fn preferences_are_kept_and_decide_when_to_check() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("new").join("updates.toml");
    let mut chosen = Preferences::load(&file);
    assert_eq!((chosen.every, chosen.track), (Every::Day, Track::Stable));
    assert!(chosen.due(1_000_000), "never checked");

    let release = Release { version: "0.4.0".into(), file: "a.exe".into(), size: 1, sha256: "00".into() };
    chosen = Preferences { every: Every::Week, track: Track::Nightly, checked: Some(1_000_000), found: Some(Found { track: Track::Nightly, release }) };
    chosen.save(&file).unwrap();
    assert_eq!(Preferences::load(&file), chosen);

    let after = |every, seconds: u64| Preferences { every, ..chosen.clone() }.due(1_000_000 + seconds);
    assert!(!after(Every::Day, 86_399) && after(Every::Day, 86_400));
    assert!(!after(Every::Week, 604_799) && after(Every::Week, 604_800));
    assert!(!after(Every::Never, 99_999_999));
    assert!(chosen.due(5), "the clock was wrong");
}
