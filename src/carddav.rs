//! Reading a CardDAV server (RFC 6352) through `libdav`, the protocol library below the
//! `vstorage` that `calg` uses (vstorage brings its own SQLite, which cannot be linked next to `rusqlite`): discovery, address
//! books, cards with their etags, and what changed since a sync token (RFC 6578).
//!
//! The password goes only to the scheme, host and port that were configured, and to the hosts named in
//! [`Options::also`]. Every request passes one place that checks this, so a redirect or an address in an answer
//! that points anywhere else is an error that names the host. A path is asked of the host whose answer named it:
//! after a redirect to a host of `also`, that one.

use base64::Engine as _;
use http::{HeaderValue, Method, Request, Response, StatusCode, Uri, header, uri::Authority};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper::body::Bytes;
use hyper_util::client::legacy::{Client, connect::HttpConnector};
use hyper_util::rt::TokioExecutor;
use libdav::CardDavClient;
use libdav::carddav::{
    FindAddressBookHomeSet, FindAddressBooks, GetAddressBookResources, service_for_url,
};
use libdav::dav::{ListResources, SyncCollection, WebDavClient};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tower_service::Service;

type Https = hyper_rustls::HttpsConnector<HttpConnector>;

/// Cards asked for in one request.
const BATCH: usize = 100;

/// Why a request did not go out or come back.
#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, String>;

/// How long and how much.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// To open a connection.
    pub connect: Duration,
    /// From sending a request to the last byte of its answer.
    pub answer: Duration,
    /// The largest answer.
    pub answer_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            connect: Duration::from_secs(20),
            answer: Duration::from_secs(120),
            answer_bytes: 64 << 20,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Further hosts the password may go to, as `host` or `host:port`, with the scheme of the configured
    /// address. Providers that hand over to numbered hosts need them.
    pub also: Vec<String>,
    pub limits: Limits,
}

/// Scheme, host and port: what a password is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Origin {
    https: bool,
    host: String,
    port: u16,
}

impl Origin {
    fn new(https: bool, authority: &Authority) -> Origin {
        Origin {
            https,
            host: authority.host().to_ascii_lowercase(),
            port: authority.port_u16().unwrap_or(if https { 443 } else { 80 }),
        }
    }

    fn of(uri: &Uri) -> Option<Origin> {
        let https = match uri.scheme_str()? {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        uri.authority().map(|a| Origin::new(https, a))
    }

    fn loopback(&self) -> bool {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    fn shown(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        let host: String = self.host.chars().take(253).collect();
        format!("{scheme}://{host}:{}", self.port)
    }
}

/// An address as a server writes it: with another scheme and host, or a path on the server asked.
/// `own` is the scheme of the configured address, for `//host/path`.
fn split(address: &str, own_https: bool) -> Result<(Option<Origin>, String)> {
    let (https, rest) = if let Some(rest) = address.strip_prefix("//") {
        (own_https, rest)
    } else if address.starts_with('/') {
        return Ok((None, address.to_owned()));
    } else {
        match address.split_once("://") {
            Some((s, rest)) if s.eq_ignore_ascii_case("https") => (true, rest),
            Some((s, rest)) if s.eq_ignore_ascii_case("http") => (false, rest),
            _ => return Err("CardDAV: the server names an address we do not follow".into()),
        }
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority: Authority = rest[..end]
        .parse()
        .map_err(|_| "CardDAV: the server names an address we do not follow".to_owned())?;
    let path = if rest[end..].starts_with('/') {
        rest[end..].to_owned()
    } else {
        format!("/{}", &rest[end..])
    };
    Ok((Some(Origin::new(https, &authority)), path))
}

#[derive(Debug)]
struct Allowed(Vec<Origin>);

impl Allowed {
    fn check(&self, origin: &Origin) -> Result<()> {
        if !origin.https && !origin.loopback() {
            return Err(format!(
                "CardDAV: {} is not encrypted; a password is sent over https only, and nothing was sent there",
                origin.shown()
            ));
        }
        if !self.0.contains(origin) {
            return Err(format!(
                "CardDAV: the server sends us to {}, which the configuration does not name; nothing was sent \
                 there. If it belongs to your provider, add the host to `also`",
                origin.shown()
            ));
        }
        Ok(())
    }
}

/// Adds the login, lets only reading methods through, only to the allowed places, within the limits.
#[derive(Clone)]
struct ReadOnly {
    client: Client<Https, String>,
    authorization: HeaderValue,
    allowed: Arc<Allowed>,
    limits: Limits,
    /// Why the last request failed, in our words.
    why: Arc<Mutex<Option<String>>>,
}

impl ReadOnly {
    fn gate(&self, request: &Request<String>) -> Result<()> {
        let reads = [Method::GET, Method::HEAD, Method::OPTIONS].contains(request.method())
            || matches!(request.method().as_str(), "PROPFIND" | "REPORT");
        if !reads {
            return Err("this reader does not write".into());
        }
        let origin = Origin::of(request.uri()).ok_or("CardDAV: an address without a host")?;
        self.allowed.check(&origin)
    }

    /// A redirect to a place the password may not go is an error that names it.
    fn redirect(&self, from: &Uri, status: StatusCode, location: &HeaderValue) -> Result<()> {
        if !status.is_redirection() {
            return Ok(());
        }
        let location = location
            .to_str()
            .map_err(|_| "CardDAV: a redirect we do not follow".to_owned())?;
        let https = from.scheme_str() == Some("https");
        match split(location, https)? {
            (Some(origin), _) => self.allowed.check(&origin),
            (None, _) => Ok(()),
        }
    }
}

impl Service<Request<String>> for ReadOnly {
    type Response = Response<Full<Bytes>>;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Error>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<std::result::Result<(), Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut request: Request<String>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let done = async {
                this.gate(&request)?;
                let from = request.uri().clone();
                request
                    .headers_mut()
                    .insert(header::AUTHORIZATION, this.authorization.clone());
                let limits = this.limits;
                let exchange = async {
                    let answer = this.client.request(request).await.map_err(|e| chain(&e))?;
                    let (mut head, body) = answer.into_parts();
                    if let Some(location) = head.headers.get(header::LOCATION) {
                        this.redirect(&from, head.status, location)?;
                        // a path is on the host that answered; the library would take the configured one
                        if head.status.is_redirection()
                            && let Some(whole) = whole(&from, location)
                        {
                            head.headers.insert(header::LOCATION, whole);
                        }
                    }
                    let body = Limited::new(body, limits.answer_bytes)
                        .collect()
                        .await
                        .map_err(|e| {
                            if e.is::<LengthLimitError>() {
                                format!(
                                    "CardDAV: an answer is larger than {} bytes",
                                    limits.answer_bytes
                                )
                            } else {
                                format!("CardDAV: the answer broke off: {e}")
                            }
                        })?;
                    Ok(Response::from_parts(head, Full::new(body.to_bytes())))
                };
                tokio::time::timeout(limits.answer, exchange)
                    .await
                    .unwrap_or_else(|_| {
                        Err(format!(
                            "CardDAV: no whole answer within {:?}",
                            limits.answer
                        ))
                    })
            };
            done.await.map_err(|why: String| {
                if let Ok(mut kept) = this.why.lock() {
                    *kept = Some(why.clone());
                }
                Error(why)
            })
        })
    }
}

/// A `Location` that is only a path, with the scheme and host of the request it answers.
fn whole(from: &Uri, location: &HeaderValue) -> Option<HeaderValue> {
    let path = location.to_str().ok()?;
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    let (scheme, host) = (from.scheme_str()?, from.authority()?);
    HeaderValue::from_str(&format!("{scheme}://{host}{path}")).ok()
}

fn chain(e: &dyn std::error::Error) -> String {
    let mut text = format!("CardDAV: {e}");
    let mut source = e.source();
    while let Some(inner) = source {
        text = format!("{text}: {inner}");
        source = inner.source();
    }
    text
}

/// A card as the server hands it out.
pub struct Item {
    pub href: String,
    pub etag: String,
    pub vcard: String,
}

/// What of a book did not come.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Gaps {
    /// Listed by the server and not handed out.
    pub missing: Vec<String>,
    /// Listed cards left unread because the cap on cards or bytes was reached.
    pub not_read: usize,
}

pub struct Book {
    pub href: String,
    pub items: Vec<Item>,
    pub missing: Vec<String>,
}

/// What happened in one address book since a sync token.
pub struct Delta {
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    /// To pass next time.
    pub token: String,
}

pub struct CardDav {
    client: CardDavClient<ReadOnly>,
    runtime: tokio::runtime::Runtime,
    allowed: Arc<Allowed>,
    /// The origin that answered the discovery: the configured one, or the one it redirected to.
    home: Origin,
    why: Arc<Mutex<Option<String>>>,
}

/// The path of an address, comparable whatever the server escaped.
fn plain_path(path: &str) -> Vec<u8> {
    let path = path
        .find("://")
        .and_then(|at| path[at + 3..].find('/').map(|p| &path[at + 3 + p..]))
        .unwrap_or(path);
    let mut out = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let rest = bytes.clone().take(2).collect::<Vec<_>>();
        match std::str::from_utf8(&rest)
            .ok()
            .filter(|h| h.len() == 2)
            .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            Some(byte) => {
                out.push(byte);
                bytes.nth(1);
            }
            None => out.push(b),
        }
    }
    out
}

impl CardDav {
    /// `url` is the server or its CardDAV context path. Plain `http` is for loopback only.
    pub fn connect(url: &str, user: &str, password: &str) -> Result<CardDav> {
        CardDav::connect_with(url, user, password, &Options::default())
    }

    pub fn connect_with(
        url: &str,
        user: &str,
        password: &str,
        options: &Options,
    ) -> Result<CardDav> {
        let url: Uri = url
            .parse()
            .map_err(|_| "CardDAV: the address is no URL".to_owned())?;
        let home = Origin::of(&url).ok_or("CardDAV: the address is no http or https URL")?;
        let mut all = vec![home.clone()];
        for host in &options.also {
            let authority: Authority = host
                .parse()
                .ok()
                .filter(|a: &Authority| !a.as_str().contains('@'))
                .ok_or("CardDAV: `also` takes host or host:port")?;
            all.push(Origin::new(home.https, &authority));
        }
        let allowed = Arc::new(Allowed(all));
        allowed.check(&home)?;
        // the provider is named so that another one in the same program cannot make this ambiguous; the one
        // rustls prefers instead would be a second cryptography library
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let mut tcp = HttpConnector::new();
        tcp.enforce_http(false);
        tcp.set_connect_timeout(Some(options.limits.connect));
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(provider)
            .map_err(|e| chain(&e))?
            .https_or_http()
            .enable_http1()
            .wrap_connector(tcp);
        let login = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        let mut authorization =
            HeaderValue::from_str(&format!("Basic {login}")).map_err(|e| chain(&e))?;
        authorization.set_sensitive(true);
        let why = Arc::new(Mutex::new(None));
        let http = ReadOnly {
            client: Client::builder(TokioExecutor::new()).build(https),
            authorization,
            allowed: allowed.clone(),
            limits: options.limits,
            why: why.clone(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| chain(&e))?;
        let configured = home.clone();
        let found = runtime.block_on(async {
            // discovery (RFC 6764): the well-known address, else the address given is the context path
            let mut web = WebDavClient::new(url.clone(), http);
            let service = service_for_url(&url).map_err(|e| chain(&e))?;
            let host = url.host().ok_or("CardDAV: the address has no host")?;
            let port = url.port_u16().unwrap_or(service.default_port());
            if let Some(found) = web
                .find_context_path(service, host, port)
                .await
                .map_err(|e| chain(&e))?
            {
                web.base_url = found;
            }
            Ok::<_, String>(CardDavClient::new(web))
        });
        let client = found.map_err(|e| said(&why, e))?;
        let home = Origin::of(&client.webdav_client.base_url).unwrap_or(configured);
        allowed.check(&home)?;
        Ok(CardDav {
            client,
            runtime,
            allowed,
            home,
            why,
        })
    }

    fn failed(&self, e: impl std::error::Error) -> String {
        said(&self.why, chain(&e))
    }

    /// An address from an answer, checked: a path on the configured server, or a whole address on another
    /// allowed one.
    fn own(&self, address: &str) -> Result<String> {
        let (origin, path) = split(address, self.home.https)?;
        match origin {
            None => Ok(path),
            Some(origin) => {
                self.allowed.check(&origin)?;
                Ok(if origin == self.home {
                    path
                } else {
                    format!("{}{path}", origin.shown())
                })
            }
        }
    }

    /// The client that asks where `address` (made by `own`) lives, and the path there.
    fn at(&self, address: &str) -> Result<(CardDavClient<ReadOnly>, String)> {
        let (origin, path) = split(address, self.home.https)?;
        let origin = origin.unwrap_or_else(|| self.home.clone());
        self.allowed.check(&origin)?;
        let mut client = self.client.clone();
        let mut parts = client.webdav_client.base_url.clone().into_parts();
        let scheme = if origin.https { "https" } else { "http" };
        parts.scheme = Some(scheme.parse().map_err(|_| "CardDAV: scheme")?);
        parts.authority = Some(
            format!("{}:{}", origin.host, origin.port)
                .parse()
                .map_err(|_| "CardDAV: host")?,
        );
        client.webdav_client.base_url = Uri::from_parts(parts).map_err(|e| chain(&e))?;
        Ok((client, path))
    }

    /// `address` (made by `own`) as named by an answer of `asked`: a path there is a path on that host.
    fn beside(&self, address: String, asked: &Origin) -> String {
        if address.starts_with('/') && *asked != self.home {
            format!("{}{address}", asked.shown())
        } else {
            address
        }
    }

    /// The address books of the person who logs in: paths, or whole addresses on another host of `also`.
    pub fn books(&self) -> Result<Vec<String>> {
        self.runtime.block_on(async {
            let principal = self
                .client
                .find_current_user_principal()
                .await
                .map_err(|e| self.failed(e))?;
            let principal = principal.ok_or("CardDAV: no user principal found")?;
            let (client, path) = self.at(&self.own(&principal.to_string())?)?;
            let answered = Origin::of(&client.webdav_client.base_url).ok_or("CardDAV: host")?;
            let homes = client
                .request(FindAddressBookHomeSet::new(&path))
                .await
                .map_err(|e| self.failed(e))?;
            let mut all = Vec::new();
            for home in homes.home_sets {
                let home = self.beside(self.own(&home.to_string())?, &answered);
                let (client, path) = self.at(&home)?;
                let found = client
                    .request(FindAddressBooks::new(&path))
                    .await
                    .map_err(|e| self.failed(e))?;
                let answered = Origin::of(&client.webdav_client.base_url).ok_or("CardDAV: host")?;
                for book in found.addressbooks {
                    all.push(self.beside(self.own(&book.href)?, &answered));
                }
            }
            Ok(all)
        })
    }

    /// Every card of a book, one at a time, up to `max_cards` and `max_bytes` of card text. What the server
    /// lists and does not hand out is named.
    pub fn read_each(
        &self,
        book: &str,
        max_cards: usize,
        max_bytes: usize,
        mut each: impl FnMut(Item),
    ) -> Result<Gaps> {
        let (client, path) = self.at(book)?;
        self.runtime.block_on(async {
            let listed = client
                .request(ListResources::new(&path))
                .await
                .map_err(|e| self.failed(e))?;
            let mut hrefs = Vec::new();
            for resource in listed.resources {
                if !resource.href.ends_with('/') {
                    self.own(&resource.href)?;
                    hrefs.push(resource.href);
                }
            }
            let mut gaps = Gaps {
                missing: Vec::new(),
                not_read: hrefs.len().saturating_sub(max_cards),
            };
            hrefs.truncate(max_cards);
            let mut bytes = 0;
            let mut asked = 0;
            for part in hrefs.chunks(BATCH) {
                if bytes >= max_bytes {
                    break;
                }
                let request =
                    GetAddressBookResources::new(&path).with_hrefs(part.iter().map(String::as_str));
                let found = client.request(request).await.map_err(|e| self.failed(e))?;
                // only what was asked for, and once
                let mut waiting: HashSet<Vec<u8>> = part.iter().map(|h| plain_path(h)).collect();
                let mut full = false;
                for resource in found.resources {
                    self.own(&resource.href)?;
                    let Ok(content) = resource.content else {
                        continue;
                    };
                    if !waiting.remove(&plain_path(&resource.href)) {
                        continue;
                    }
                    bytes += content.data.len();
                    if full || bytes > max_bytes {
                        full = true;
                        gaps.not_read += 1;
                        continue;
                    }
                    each(Item {
                        href: resource.href,
                        etag: content.etag,
                        vcard: content.data,
                    });
                }
                gaps.missing.extend(
                    part.iter()
                        .filter(|h| waiting.contains(&plain_path(h)))
                        .cloned(),
                );
                asked += part.len();
            }
            gaps.not_read += hrefs.len() - asked;
            Ok(gaps)
        })
    }

    /// Every card of a book, without caps.
    pub fn read(&self, book: &str) -> Result<Book> {
        let mut items = Vec::new();
        let gaps = self.read_each(book, usize::MAX, usize::MAX, |item| items.push(item))?;
        Ok(Book {
            href: book.to_owned(),
            items,
            missing: gaps.missing,
        })
    }

    /// One card of a book; `None` when the server does not hand it out.
    pub fn card(&self, book: &str, href: &str) -> Result<Option<Item>> {
        let (client, path) = self.at(book)?;
        self.own(href)?;
        let found = self
            .runtime
            .block_on(client.request(GetAddressBookResources::new(&path).with_hrefs([href])))
            .map_err(|e| self.failed(e))?;
        Ok(found.resources.into_iter().find_map(|r| {
            (plain_path(&r.href) == plain_path(href))
                .then(|| r.content.ok())
                .flatten()
                .map(|c| Item {
                    href: r.href,
                    etag: c.etag,
                    vcard: c.data,
                })
        }))
    }

    /// `None` as token: everything, and the first token. A token the server no longer knows is an error.
    pub fn changes(&self, book: &str, since: Option<&str>) -> Result<Delta> {
        let (client, path) = self.at(book)?;
        let mut request = SyncCollection::new(&path);
        if let Some(token) = since {
            request = request.with_sync_token(token);
        }
        let found = self
            .runtime
            .block_on(client.request(request))
            .map_err(|e| self.failed(e))?;
        let mut changed = Vec::new();
        for resource in found.changed {
            self.own(&resource.href)?;
            changed.push(resource.href);
        }
        for href in &found.deleted {
            self.own(href)?;
        }
        Ok(Delta {
            changed,
            removed: found.deleted,
            token: found.new_sync_token,
        })
    }
}

/// Our own words for what stopped the last request, else the library's.
fn said(why: &Mutex<Option<String>>, other: String) -> String {
    why.lock().ok().and_then(|mut w| w.take()).unwrap_or(other)
}
