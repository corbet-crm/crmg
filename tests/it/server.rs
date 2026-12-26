//! CardDAV against a throwaway server (loopback, data below the target folder). Without
//! `CRMG_TEST_STALWART` and `CRMG_TEST_STALWART_CLI` the test says so and passes.

use crmg::carddav::CardDav;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PASSWORD: &str = "account-pw-0123456";
const OWNER: &str = "one@example.test";

struct Server(Child, PathBuf);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_for(child: &mut Child, port: u16) {
    let end = Instant::now() + Duration::from_secs(90);
    while Instant::now() < end && child.try_wait().unwrap().is_none() {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the server did not come up");
}

fn start() -> Option<(Server, String)> {
    let get = |n: &str| {
        std::env::var_os(n)
            .map(PathBuf::from)
            .filter(|p| p.is_file())
    };
    let Some((server, cli)) = get("CRMG_TEST_STALWART").zip(get("CRMG_TEST_STALWART_CLI")) else {
        eprintln!("skipped: set CRMG_TEST_STALWART and CRMG_TEST_STALWART_CLI to run it");
        return None;
    };
    let (setup, port) = (free_port(), free_port());
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("stalwart-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("http://127.0.0.1:{port}");
    let config = dir.join("config.json");
    std::fs::write(
        &config,
        format!(
            "{{\"@type\":\"Sqlite\",\"path\":{:?}}}",
            dir.join("db.sqlite")
        ),
    )
    .unwrap();
    let command = |program: &Path| {
        let mut c = Command::new(program);
        c.env("HOME", &dir)
            .env("XDG_CACHE_HOME", dir.join("cache"))
            .env("XDG_CONFIG_HOME", dir.join("config"));
        c
    };
    let spawn = |extra: &[(&str, String)]| {
        let mut c = command(&server);
        c.arg(format!("--config={}", config.display()))
            .env("STALWART_RECOVERY_ADMIN", "admin:throwaway-admin-pw")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c.envs(extra.iter().map(|(k, v)| (k, v)));
        c.spawn().unwrap()
    };
    let mut first = Server(
        spawn(&[
            ("STALWART_RECOVERY_MODE", "true".into()),
            ("STALWART_RECOVERY_MODE_PORT", setup.to_string()),
        ]),
        dir.join("none"),
    );
    wait_for(&mut first.0, setup);
    let object = |o: &str, k: &str, v: serde_json::Value| {
        serde_json::json!({"@type": "create", "object": o, "value": {k: v}}).to_string() + "\n"
    };
    let plan = object("Domain", "dom", serde_json::json!({"name": "example.test"}))
        + &object(
            "NetworkListener",
            "http1",
            serde_json::json!({"name": "http", "protocol": "http",
                  "bind": {format!("127.0.0.1:{port}"): true}, "implicitTls": false}),
        )
        + &object(
            "Account",
            "one",
            serde_json::json!({"@type": "User", "name": "one", "domainId": "#dom",
                  "credentials": {"0": {"@type": "Password", "secret": PASSWORD}}}),
        );
    std::fs::write(dir.join("plan.ndjson"), plan).unwrap();
    let out = command(&cli)
        .args(["apply", "--file"])
        .arg(dir.join("plan.ndjson"))
        .env("STALWART_URL", format!("http://127.0.0.1:{setup}"))
        .env("STALWART_USER", "admin")
        .env("STALWART_PASSWORD", "throwaway-admin-pw")
        .output()
        .unwrap();
    drop(first);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut running = Server(spawn(&[("STALWART_PUBLIC_URL", url.clone())]), dir.clone());
    wait_for(&mut running.0, port);
    Some((running, url))
}

/// The test writes its cards itself (curl): the reader cannot.
fn put(url: &str, path: &str, name: &str) {
    let card = format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{name}\r\nFN:{name}\r\nEMAIL:{name}@example.org\r\nEND:VCARD\r\n"
    );
    let out = Command::new("curl")
        .args([
            "-sfS",
            "-m",
            "20",
            "-u",
            &format!("{OWNER}:{PASSWORD}"),
            "-X",
            "PUT",
            "-H",
            "Content-Type: text/vcard",
        ])
        .args(["--data-binary", &card, &format!("{url}{path}{name}.vcf")])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn carddav_is_discovered_read_and_followed() {
    let Some((_server, url)) = start() else {
        return;
    };
    let dav = CardDav::connect(&url, OWNER, PASSWORD).unwrap();
    let books = dav.books().unwrap();
    assert_eq!(books.len(), 1, "{books:?}");
    put(&url, &books[0], "anna");
    let first = dav.changes(&books[0], None).unwrap();
    assert_eq!(first.changed.len(), 1);
    put(&url, &books[0], "bert");
    let next = dav.changes(&books[0], Some(&first.token)).unwrap();
    assert_eq!((next.changed.len(), next.removed.len()), (1, 0));
    let book = dav.read(&books[0]).unwrap();
    assert_eq!(book.items.len(), 2);
    assert!(
        book.items
            .iter()
            .all(|i| !i.etag.is_empty() && crmg::vcards(&i.vcard).cards.len() == 1)
    );
    // the reading changed nothing
    let after = dav.changes(&books[0], Some(&next.token)).unwrap();
    assert!(after.changed.is_empty() && after.removed.is_empty());
}
