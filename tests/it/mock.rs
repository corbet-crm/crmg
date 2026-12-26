//! A CardDAV server made of fixed answers, on loopback, that notes who asked with the password.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

pub struct Ask {
    pub method: String,
    pub path: String,
    pub authorization: bool,
    pub body: String,
}

pub enum Say {
    /// Status, extra headers, body.
    Answer(u16, String, String),
    /// Take the request and never answer.
    Nothing,
}

type Script = dyn Fn(&Ask) -> Option<Say> + Send + Sync;

pub struct Mock {
    pub port: u16,
    pub asked: Arc<Mutex<Vec<Ask>>>,
}

pub fn multistatus(inner: &str) -> Say {
    Say::Answer(
        207,
        "Content-Type: application/xml\r\n".into(),
        format!(
            "<?xml version=\"1.0\"?><multistatus xmlns=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:carddav\">{inner}</multistatus>"
        ),
    )
}

pub fn response(href: &str, prop: &str) -> String {
    format!(
        "<response><href>{href}</href><propstat><prop>{prop}</prop><status>HTTP/1.1 200 OK</status></propstat></response>"
    )
}

pub fn redirect(to: &str) -> Say {
    Say::Answer(307, format!("Location: {to}\r\n"), String::new())
}

pub fn card(name: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{name}\r\nFN:{name}\r\nEND:VCARD\r\n")
}

pub fn card_response(href: &str, name: &str) -> String {
    response(
        href,
        &format!(
            "<getetag>\"1\"</getetag><C:address-data>{}</C:address-data>",
            card(name)
        ),
    )
}

/// What a server with one book and two cards says.
fn usual(ask: &Ask) -> Say {
    let listed = |name: &str| {
        response(
            &format!("/h/book/{name}.vcf"),
            "<getetag>\"1\"</getetag><resourcetype/>",
        )
    };
    match (ask.method.as_str(), ask.path.as_str()) {
        ("GET", _) => Say::Answer(404, String::new(), String::new()),
        ("PROPFIND", "/") => multistatus(&response(
            "/",
            "<current-user-principal><href>/p/</href></current-user-principal>",
        )),
        ("PROPFIND", "/p/") => multistatus(&response(
            "/p/",
            "<C:addressbook-home-set><href>/h/</href></C:addressbook-home-set>",
        )),
        ("PROPFIND", "/h/") => multistatus(&response(
            "/h/book/",
            "<resourcetype><collection/><C:addressbook/></resourcetype>",
        )),
        ("PROPFIND", "/h/book/") => multistatus(&(listed("a") + &listed("b"))),
        ("REPORT", _) if ask.body.contains("sync-collection") => multistatus(&format!(
            "{}<sync-token>urn:t:1</sync-token>",
            response("/h/book/a.vcf", "<getetag>\"1\"</getetag>")
        )),
        ("REPORT", _) => multistatus(
            &(card_response("/h/book/a.vcf", "a") + &card_response("/h/book/b.vcf", "b")),
        ),
        _ => Say::Answer(404, String::new(), String::new()),
    }
}

fn serve(stream: TcpStream, asked: &Mutex<Vec<Ask>>, script: &Script) -> Option<()> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, path) = (words.next()?.to_owned(), words.next()?.to_owned());
    let (mut length, mut authorization) = (0, false);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        if header.trim().is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().ok()?;
        }
        authorization |= name.eq_ignore_ascii_case("authorization");
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let ask = Ask {
        method,
        path,
        authorization,
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let say = script(&ask).unwrap_or_else(|| usual(&ask));
    asked.lock().ok()?.push(ask);
    let mut stream = stream;
    match say {
        Say::Answer(status, headers, body) => {
            write!(
                stream,
                "HTTP/1.1 {status} x\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .ok()?;
        }
        // held open until the other side gives up
        Say::Nothing => drop(reader.read_to_end(&mut Vec::new())),
    }
    Some(())
}

impl Mock {
    pub fn start(script: impl Fn(&Ask) -> Option<Say> + Send + Sync + 'static) -> Mock {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (kept, script): (_, Arc<Script>) = (asked.clone(), Arc::new(script));
        // ends with the test program
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (kept, script) = (kept.clone(), script.clone());
                std::thread::spawn(move || serve(stream, &kept, &*script));
            }
        });
        Mock { port, asked }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}
