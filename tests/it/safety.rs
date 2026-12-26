//! Where the password may go, and what bounds a server that answers badly.

use crate::mock::{Mock, Say, card_response, multistatus, redirect, response};
use crmg::carddav::{CardDav, Limits, Options};
use std::time::Duration;

const PASSWORD: &str = "made-up-password";
const BOOK: &str = "/h/book/";

/// Everything the reader does, in order; the first error.
fn all(url: &str, options: &Options) -> Result<(), String> {
    let dav = CardDav::connect_with(url, "one", PASSWORD, options)?;
    for book in dav.books()? {
        dav.read_each(&book, 100, 1 << 20, |_| {})?;
        dav.changes(&book, None)?;
    }
    Ok(())
}

/// The kinds of request, by method, path and a word of the body.
const KINDS: [(&str, &str, &str); 7] = [
    ("GET", "/.well-known/carddav", ""),
    ("PROPFIND", "/", ""),
    ("PROPFIND", "/p/", ""),
    ("PROPFIND", "/h/", ""),
    ("PROPFIND", BOOK, ""),
    ("REPORT", BOOK, "multiget"),
    ("REPORT", BOOK, "sync-collection"),
];

fn refused(error: &str, host: &str, other: &Mock) {
    assert!(error.contains(host), "{host}: {error}");
    assert!(!error.contains(PASSWORD), "{error}");
    let asked = other.asked.lock().unwrap();
    assert!(asked.is_empty(), "the other server was asked");
}

#[test]
fn a_redirect_elsewhere_is_an_error_for_every_request_kind() {
    for (method, path, word) in KINDS {
        let other = Mock::start(|_| None);
        let to = other.url();
        let server = Mock::start(move |ask| {
            (ask.method == method && ask.path == path && ask.body.contains(word))
                .then(|| redirect(&format!("{to}{path}")))
        });
        let error = all(&server.url(), &Options::default()).expect_err(path);
        refused(&error, &format!("127.0.0.1:{}", other.port), &other);
    }
}

#[test]
fn a_redirect_to_an_unencrypted_host_is_refused() {
    for to in ["http://dav.example.com/x", "//192.0.2.7/x", "ftp://x/y"] {
        let server = Mock::start(move |ask| (ask.method == "GET").then(|| redirect(to)));
        let error = all(&server.url(), &Options::default()).expect_err(to);
        assert!(error.contains("CardDAV"), "{error}");
        assert!(!error.contains(PASSWORD), "{error}");
    }
    // and an address that was configured without encryption is not used at all
    let error = CardDav::connect("http://dav.example.com", "one", PASSWORD).err();
    assert!(error.is_some_and(|e| e.contains("https only")));
}

#[test]
fn an_address_of_another_host_in_an_answer_is_an_error() {
    // where the address stands: principal, home set, book, listed card, fetched card, changed card
    for at in 0..6 {
        let other = Mock::start(|_| None);
        let there = other.url();
        let server = Mock::start(move |ask| {
            let kind = KINDS
                .iter()
                .position(|(m, p, w)| ask.method == *m && ask.path == *p && ask.body.contains(w))?;
            (kind == at + 1).then(|| {
                let prop = |p: &str| response(&ask.path, p);
                multistatus(&match at {
                    0 => prop(&format!(
                        "<current-user-principal><href>{there}/p/</href></current-user-principal>"
                    )),
                    1 => prop(&format!(
                        "<C:addressbook-home-set><href>{there}/h/</href></C:addressbook-home-set>"
                    )),
                    2 => response(
                        &format!("{there}{BOOK}"),
                        "<resourcetype><collection/><C:addressbook/></resourcetype>",
                    ),
                    3 => response(&format!("{there}{BOOK}a.vcf"), "<getetag>\"1\"</getetag>"),
                    4 => card_response(&format!("{there}{BOOK}a.vcf"), "a"),
                    _ => format!(
                        "{}<sync-token>urn:t:1</sync-token>",
                        response(&format!("{there}{BOOK}a.vcf"), "<getetag>\"1\"</getetag>")
                    ),
                })
            })
        });
        let error = all(&server.url(), &Options::default()).expect_err(&at.to_string());
        refused(&error, &format!("127.0.0.1:{}", other.port), &other);
    }
}

#[test]
fn a_host_the_configuration_names_gets_the_password() {
    let other = Mock::start(|_| None);
    let there = other.url();
    let server = Mock::start(move |ask| {
        (ask.path == "/p/").then(|| {
            multistatus(&response(
                "/p/",
                &format!(
                    "<C:addressbook-home-set><href>{there}/h/</href></C:addressbook-home-set>"
                ),
            ))
        })
    });
    let options = Options {
        also: vec![format!("127.0.0.1:{}", other.port)],
        ..Options::default()
    };
    let dav = CardDav::connect_with(&server.url(), "one", PASSWORD, &options).unwrap();
    let books = dav.books().unwrap();
    assert_eq!(books, [format!("{}{BOOK}", other.url())]);
    assert_eq!(dav.read(&books[0]).unwrap().items.len(), 2);
    assert_eq!(dav.changes(&books[0], None).unwrap().changed.len(), 1);
    assert!(dav.card(&books[0], "/h/book/a.vcf").unwrap().is_some());
    let asked = other.asked.lock().unwrap();
    assert!(asked.len() >= 4 && asked.iter().all(|a| a.authorization));
}

#[test]
fn silence_and_size_end_a_request() {
    let server = Mock::start(|ask| (ask.method == "PROPFIND").then_some(Say::Nothing));
    let limits = Limits {
        answer: Duration::from_millis(300),
        ..Limits::default()
    };
    let options = Options {
        limits,
        ..Options::default()
    };
    let error = all(&server.url(), &options).unwrap_err();
    assert!(error.contains("no whole answer"), "{error}");
    let server = Mock::start(|_| None);
    let options = Options {
        limits: Limits {
            answer_bytes: 100,
            ..Limits::default()
        },
        ..Options::default()
    };
    let error = all(&server.url(), &options).unwrap_err();
    assert!(error.contains("larger than 100 bytes"), "{error}");
}

#[test]
fn every_listed_card_comes_back_or_is_named() {
    // one card is left out, or refused
    for other in [
        String::new(),
        "<response><href>/h/book/b.vcf</href><status>HTTP/1.1 403 Forbidden</status></response>"
            .to_owned(),
    ] {
        let server = Mock::start(move |ask| {
            (ask.body.contains("multiget"))
                .then(|| multistatus(&(card_response("/h/book/a.vcf", "a") + &other)))
        });
        let dav = CardDav::connect(&server.url(), "one", PASSWORD).unwrap();
        let book = dav.read(BOOK).unwrap();
        assert_eq!(book.items.len(), 1);
        assert_eq!(book.missing, ["/h/book/b.vcf"]);
    }
}

#[test]
fn the_caps_on_cards_and_bytes_are_counted() {
    let server = Mock::start(|_| None);
    let dav = CardDav::connect(&server.url(), "one", PASSWORD).unwrap();
    for (cards, bytes) in [(1, 1 << 20), (10, 80)] {
        let mut taken = 0;
        let gaps = dav.read_each(BOOK, cards, bytes, |_| taken += 1).unwrap();
        assert_eq!((taken, gaps.not_read), (1, 1), "{cards} {bytes}");
    }
}

#[test]
fn after_a_redirect_to_a_named_host_paths_are_asked_there() {
    // the whole server moved: the well-known address points at the other one
    for to_path in [false, true] {
        let other = Mock::start(move |ask| {
            (to_path && ask.path == "/.well-known/carddav").then(|| redirect("/"))
        });
        let there = format!("{}/.well-known/carddav", other.url());
        let there = if to_path {
            there
        } else {
            format!("{}/", other.url())
        };
        let server = Mock::start(move |ask| (ask.method == "GET").then(|| redirect(&there)));
        let options = Options {
            also: vec![format!("127.0.0.1:{}", other.port)],
            ..Options::default()
        };
        all(&server.url(), &options).unwrap();
        let asked = server.asked.lock().unwrap();
        assert!(asked.iter().all(|a| a.method == "GET"), "{to_path}");
        let asked = other.asked.lock().unwrap();
        assert!(asked.iter().any(|a| a.path == BOOK && a.authorization));
    }
    // only the principal is elsewhere: what its host names by path is there too
    let other = Mock::start(|_| None);
    let there = other.url();
    let server = Mock::start(move |ask| {
        (ask.path == "/").then(|| {
            multistatus(&response(
                "/",
                &format!(
                    "<current-user-principal><href>{there}/p/</href></current-user-principal>"
                ),
            ))
        })
    });
    let options = Options {
        also: vec![format!("127.0.0.1:{}", other.port)],
        ..Options::default()
    };
    let dav = CardDav::connect_with(&server.url(), "one", PASSWORD, &options).unwrap();
    assert_eq!(dav.books().unwrap(), [format!("{}{BOOK}", other.url())]);
    let asked = server.asked.lock().unwrap();
    assert!(asked.iter().all(|a| !a.path.starts_with("/h/")));
}
