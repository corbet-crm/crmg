//! vCard files and texts, with our own limits in front of the converter: the only module that knows it.
//! The input is cut into single cards here, the converter gets one at a time, and what went in is compared
//! with what came out. Every property is in the card or named in [`Read::lost`].

use calcard::{Entry, Parser};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

/// The largest card taken (a picture inside it counts).
pub const MAX_CARD_BYTES: usize = 4 << 20;
/// The most lines of one card.
pub const MAX_CARD_LINES: usize = 50_000;
/// Line numbers kept for each kind of loss.
const LINES_KEPT: usize = 20;

/// One card as [`for_each_card`] hands it out.
pub struct Found {
    pub card: Value,
    /// The text the card was made from, as written (unreadable bytes read as Latin-1).
    pub original: String,
    /// Where that text is in the input, in bytes.
    pub range: Range<usize>,
}

/// What [`for_each_card`] could not take.
#[derive(Debug, Default)]
pub struct Report {
    /// Cards, and runs of other text, that were not taken.
    pub refused: usize,
    /// What is not in the cards, by kind.
    pub lost: Vec<Lost>,
}

/// What a text of vCards holds.
#[derive(Debug, Default)]
pub struct Read {
    pub cards: Vec<Value>,
    /// The text each card was made from, in the order of `cards`.
    pub originals: Vec<String>,
    /// Cards, and runs of other text, that were not taken.
    pub refused: usize,
    /// What is not in the cards, by kind.
    pub lost: Vec<Lost>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Lost {
    pub kind: String,
    pub count: usize,
    /// The first line numbers, at most 20.
    pub lines: Vec<usize>,
}

#[derive(Default)]
struct Losses(BTreeMap<String, (usize, Vec<usize>)>);

impl Losses {
    fn add(&mut self, kind: &str, line: usize) {
        let entry = self.0.entry(kind.to_owned()).or_default();
        entry.0 += 1;
        if entry.1.len() < LINES_KEPT {
            entry.1.push(line);
        }
    }
}

/// The card being gathered.
#[derive(Default)]
struct Open<'a> {
    start: usize,
    lines: Vec<&'a [u8]>,
    bytes: usize,
    /// Where its first line starts in the input.
    from: usize,
    /// Components opened inside it.
    depth: usize,
    /// Cards embedded in an `AGENT:` that are still open (vCard 2.1).
    embedded: usize,
    refused: Option<&'static str>,
}

/// The word after `BEGIN:` or `END:`, whatever the group and case of the line.
fn marker<'a>(line: &'a [u8], word: &str) -> Option<&'a [u8]> {
    if line.first().is_some_and(|c| c.is_ascii_whitespace()) {
        return None;
    }
    let colon = line.iter().position(|&c| c == b':')?;
    let name = line[..colon].rsplit(|&c| c == b'.').next()?;
    name.trim_ascii()
        .eq_ignore_ascii_case(word.as_bytes())
        .then(|| line[colon + 1..].trim_ascii())
}

/// Whether the last line that says anything is an `AGENT:` with no value: then a card follows that belongs to
/// this one (vCard 2.1).
fn agent_open(lines: &[&[u8]]) -> bool {
    lines
        .iter()
        .rev()
        .find(|l| !l.trim_ascii().is_empty())
        .is_some_and(|line| {
            let line = String::from_utf8_lossy(line);
            let Some(at) = colon(&line) else {
                return false;
            };
            let name = line[..at].split(';').next().unwrap_or_default();
            let name = name.rsplit('.').next().unwrap_or_default();
            name.trim().eq_ignore_ascii_case("AGENT") && line[at + 1..].trim().is_empty()
        })
}

/// Every vCard of a text or file (2.1, 3.0, 4.0), all kept: [`for_each_card`] for one at a time.
pub fn vcards(input: impl AsRef<[u8]>) -> Read {
    let mut read = Read::default();
    let report = for_each_card(input.as_ref(), |found| {
        read.cards.push(found.card);
        read.originals.push(found.original);
    });
    read.refused = report.refused;
    read.lost = report.lost;
    read
}

/// Every vCard of the input, handed out one by one. What JSContact has no member for is kept in its `vCard`
/// members.
pub fn for_each_card(input: &[u8], mut each: impl FnMut(Found)) -> Report {
    let bom = if input.starts_with(b"\xef\xbb\xbf") {
        3
    } else {
        0
    };
    let input = &input[bom..];
    let ends = if input.contains(&b'\n') { b'\n' } else { b'\r' };
    let mut refused = 0;
    let mut lost = Losses::default();
    let mut open: Option<Open> = None;
    let mut outside = false;
    let mut next = 0;
    for (at, line) in input.split(|&c| c == ends).enumerate() {
        let from = next;
        next += line.len() + 1;
        let (number, line) = (at + 1, line.strip_suffix(b"\r").unwrap_or(line));
        let is_vcard = |word| marker(line, word).is_some_and(|w| w.eq_ignore_ascii_case(b"VCARD"));
        let vcard = is_vcard("BEGIN");
        if let Some(card) = open.as_mut() {
            let embedded = card.embedded > 0 || (vcard && agent_open(&card.lines));
            if embedded {
                // the card of an agent is not this card: it is named, and this one goes on
                if vcard {
                    if card.embedded == 0 {
                        lost.add("embedded card (AGENT) not carried over", number);
                    }
                    card.embedded += 1;
                } else if is_vcard("END") {
                    card.embedded -= 1;
                }
                card.bytes += line.len() + 1;
                if card.bytes > MAX_CARD_BYTES {
                    card.refused = Some("card too large");
                    card.lines = Vec::new();
                }
                continue;
            }
        }
        if vcard {
            // whatever was open has no end
            if let Some(card) = open.take() {
                refused += 1;
                lost.add(card.refused.unwrap_or("card without END"), card.start);
            }
            open = Some(Open {
                start: number,
                from,
                ..Open::default()
            });
            outside = false;
        }
        let Some(card) = open.as_mut() else {
            if !line.trim_ascii().is_empty() {
                if !outside {
                    refused += 1;
                    lost.add("text outside a card", number);
                }
                outside = true;
            }
            continue;
        };
        card.bytes += line.len() + 1;
        if card.refused.is_none() {
            if card.bytes > MAX_CARD_BYTES || card.lines.len() >= MAX_CARD_LINES {
                card.refused = Some("card too large");
                card.lines = Vec::new();
            } else {
                card.lines.push(line);
            }
        }
        if !vcard && marker(line, "BEGIN").is_some() {
            card.depth += 1;
            card.refused = Some("nested BEGIN");
        } else if marker(line, "END").is_some() {
            if card.depth > 0 {
                card.depth -= 1;
            } else if let Some(card) = open.take() {
                let range = bom + card.from..bom + from + line.len();
                match card.refused {
                    None => match one(&card, &mut lost) {
                        Some(json) => each(Found {
                            card: json,
                            original: decoded(input[card.from..from + line.len()].to_vec()).0,
                            range,
                        }),
                        None => {
                            refused += 1;
                            lost.add("unreadable card", card.start);
                        }
                    },
                    Some(why) => {
                        refused += 1;
                        lost.add(why, card.start);
                    }
                }
            }
        }
    }
    if let Some(card) = open {
        refused += 1;
        lost.add(card.refused.unwrap_or("card without END"), card.start);
    }
    Report {
        refused,
        lost: lost
            .0
            .into_iter()
            .map(|(kind, (count, lines))| Lost { kind, count, lines })
            .collect(),
    }
}

/// One property as written, unfolded.
struct Property {
    line: usize,
    name: String,
    /// The parameters, uppercased.
    parameters: String,
    value: String,
}

/// The place of the colon that ends the name and parameters.
fn colon(line: &str) -> Option<usize> {
    let mut quoted = false;
    line.char_indices().find_map(|(i, c)| {
        quoted ^= c == '"';
        (c == ':' && !quoted).then_some(i)
    })
}

fn properties(text: &str, start: usize, lost: &mut Losses) -> Vec<Property> {
    let mut logical: Vec<(usize, String)> = Vec::new();
    let mut soft = false;
    for (at, line) in text.lines().enumerate() {
        let continued = line.starts_with([' ', '\t']);
        match logical.last_mut() {
            Some((_, last)) if continued || soft => {
                if soft {
                    last.pop();
                }
                last.push_str(if continued { &line[1..] } else { line });
            }
            _ => logical.push((start + at, line.to_owned())),
        }
        // quoted-printable breaks a line with a `=` at its end (vCard 2.1)
        soft = logical.last().is_some_and(|(_, l)| {
            l.ends_with('=')
                && colon(l)
                    .is_some_and(|c| l[..c].to_ascii_uppercase().contains("QUOTED-PRINTABLE"))
        });
    }
    let mut all = Vec::new();
    for (line, whole) in logical {
        if whole.trim().is_empty() {
            continue;
        }
        let Some(at) = colon(&whole) else {
            lost.add("broken line", line);
            continue;
        };
        let (head, value) = (&whole[..at], &whole[at + 1..]);
        let (name, parameters) = head.split_once(';').unwrap_or((head, ""));
        let name = name.rsplit('.').next().unwrap_or_default().trim();
        all.push(Property {
            line,
            name: name.to_ascii_uppercase(),
            parameters: parameters.to_ascii_uppercase(),
            value: value.to_owned(),
        });
    }
    all
}

fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Every text and key of the card, without punctuation; dates also as `YYYYMMDD`.
fn gather(value: &Value, all: &mut HashSet<String>) {
    match value {
        Value::String(s) => drop(all.insert(plain(s))),
        Value::Number(n) => drop(all.insert(n.to_string())),
        Value::Bool(_) | Value::Null => {}
        Value::Array(list) => list.iter().for_each(|v| gather(v, all)),
        Value::Object(map) => {
            if let (Some(month), Some(day)) = (map.get("month"), map.get("day")) {
                let (month, day) = (month.as_u64().unwrap_or(0), day.as_u64().unwrap_or(0));
                all.insert(match map.get("year").and_then(Value::as_u64) {
                    Some(year) => format!("{year:04}{month:02}{day:02}"),
                    None => format!("{month:02}{day:02}"),
                });
            }
            for (key, value) in map {
                all.insert(plain(key));
                gather(value, all);
            }
        }
    }
}

fn quoted_printable(value: &str) -> String {
    let mut out = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        if b != b'=' {
            out.push(b);
            continue;
        }
        let hex = [bytes.next(), bytes.next()];
        let digit = |b: Option<u8>| b.and_then(|b| char::from(b).to_digit(16));
        if let (Some(high), Some(low)) = (digit(hex[0]), digit(hex[1])) {
            out.push((high * 16 + low) as u8);
        }
    }
    String::from_utf8(out)
        .unwrap_or_else(|e| e.into_bytes().iter().map(|&b| char::from(b)).collect())
}

/// Whether what the property says is somewhere in the card.
fn carried(property: &Property, whole: &HashSet<String>, joined: &str) -> bool {
    let decoded;
    let value = if property.parameters.contains("QUOTED-PRINTABLE") {
        decoded = quoted_printable(&property.value);
        &decoded
    } else {
        &property.value
    };
    let unescaped = value.replace("\\n", "\n").replace("\\N", "\n");
    // short words must be a value of their own, longer ones may be part of one
    let there = |part: &str| {
        let part = plain(part);
        part.is_empty() || whole.contains(&part) || (part.len() > 3 && joined.contains(&part))
    };
    there(&unescaped) || unescaped.split([';', ',']).take(200).all(there)
}

/// The text of bytes that should be UTF-8, and whether they were not.
pub fn decoded(bytes: Vec<u8>) -> (String, bool) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, false),
        // every byte is a character of Latin-1, so nothing is dropped
        Err(e) => (
            e.into_bytes().iter().map(|&b| char::from(b)).collect(),
            true,
        ),
    }
}

fn one(card: &Open, lost: &mut Losses) -> Option<Value> {
    let (text, guessed) = decoded(card.lines.join(&b'\n'));
    if guessed {
        // said, because it is a guess
        lost.add("not UTF-8, read as Latin-1", card.start);
    }
    let properties = properties(&text, card.start, lost);
    let converted = match Parser::new(&text).entry() {
        Entry::VCard(card) => {
            let json = card.into_jscontact::<String, String>().to_string_pretty();
            serde_json::from_str::<Value>(&json).ok()
        }
        _ => None,
    };
    let converted = converted?;
    let mut whole = HashSet::new();
    gather(&converted, &mut whole);
    let joined = whole
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("|");
    for property in &properties {
        let structure = matches!(property.name.as_str(), "BEGIN" | "END" | "VERSION");
        if !structure && !carried(property, &whole, &joined) {
            lost.add(
                &format!("property not carried over: {}", property.name),
                property.line,
            );
        }
    }
    Some(converted)
}
