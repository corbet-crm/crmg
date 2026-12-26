const TEXT: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:card-1\r\nFN:J\u{fc}rg M\u{fc}ller\r\nN:M\u{fc}ller;J\u{fc}rg;;;\r\nEMAIL;TYPE=WORK:juerg@example.org\r\nTEL;TYPE=CELL:+41 79 000 00 01\r\nADR:;;Weg 1;Ort;;8000;CH\r\nX-CUSTOM;X-P=1:kept value\r\nitem1.URL:https://example.org/j\r\nitem1.X-ABLABEL:labelled\r\nNOTE:line one\\nline two\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nFN:Second\r\nBDAY:19800101\r\nPHOTO:data:image/png;base64,iVBORw0KGgo=\r\nEND:VCARD\r\nnot a card\r\n";

#[test]
fn every_value_of_a_vcard_is_in_the_card() {
    let read = crmg::vcards(TEXT);
    assert_eq!(read.cards.len(), 2);
    assert_eq!(read.refused, 1);
    let first = read.cards[0].to_string();
    for value in [
        "card-1",
        "J\u{fc}rg M\u{fc}ller",
        "juerg@example.org",
        "+41 79 000 00 01",
        "Weg 1",
        "Ort",
        "8000",
        "CH",
        "kept value",
        "https://example.org/j",
        "labelled",
        "line one\\nline two",
    ] {
        assert!(first.contains(value), "{value}: {first}");
    }
    let second = read.cards[1].to_string();
    for value in ["Second", "1980", "iVBORw0KGgo"] {
        assert!(second.contains(value), "{value}: {second}");
    }
}

fn card(body: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:4.0\r\n{body}END:VCARD\r\n")
}

fn lost(read: &crmg::Read, kind: &str) -> usize {
    read.lost
        .iter()
        .filter(|l| l.kind == kind)
        .map(|l| l.count)
        .sum()
}

#[test]
fn every_property_is_in_the_card_or_named_and_the_text_is_kept() {
    let read = crmg::vcards(TEXT);
    assert_eq!(read.originals.len(), 2);
    assert!(read.originals[0].contains("X-CUSTOM;X-P=1:kept value"));
    assert_eq!(read.lost.len(), 1, "{:?}", read.lost);
    assert_eq!(read.lost[0].kind, "text outside a card");
    let rich = card(
        "KIND:individual\r\nFN:Kim Muster\r\nN:Muster;Kim;;;Jr.\r\nNICKNAME:Kimmy\r\nBDAY:--0501\r\nANNIVERSARY:20100607\r\nGENDER:F\r\nORG:Example AG;Research\r\nTITLE:Lead\r\nROLE:Chair\r\nCATEGORIES:club,work\r\nREV:20240101T120000Z\r\nTZ:Europe/Zurich\r\nGEO:geo:47.1,8.5\r\nLANG;PREF=1:de\r\nIMPP:xmpp:kim@example.org\r\nRELATED;TYPE=spouse:urn:uuid:00000000-0000-4000-8000-000000000009\r\nPRODID:-//made up//EN\r\n",
    );
    let read = crmg::vcards(rich);
    assert!(read.lost.is_empty(), "{:?}\n{}", read.lost, read.cards[0]);
    let old = "BEGIN:VCARD\r\nVERSION:2.1\r\nFN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:J=C3=BCrg M=C3=BCller with a very=\r\n long name\r\nTEL;CELL:+41790000002\r\nEND:VCARD\r\n";
    let read = crmg::vcards(old);
    assert_eq!(read.cards.len(), 1);
    assert!(read.lost.is_empty(), "{:?}\n{}", read.lost, read.cards[0]);
}

#[test]
fn what_cannot_be_read_is_named_with_its_line() {
    // nesting, however deep, neither overflows nor passes
    let read = crmg::vcards("BEGIN:VCARD\r\n".repeat(200_000));
    assert_eq!((read.cards.len(), read.refused), (0, 200_000));
    assert_eq!(lost(&read, "card without END"), 200_000);
    assert_eq!(read.lost[0].lines.len(), 20);
    let deep = card(&format!("FN:x\r\n{}", "BEGIN:VEVENT\r\n".repeat(200_000)));
    let read = crmg::vcards(deep + &card("FN:after\r\n"));
    assert_eq!(lost(&read, "nested BEGIN"), 1);
    assert_eq!(read.cards.len(), 1);
    // a truncated file, and a card without END before a whole one
    let whole = card("FN:Whole\r\n");
    let read = crmg::vcards(format!("{whole}BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Trunc"));
    assert_eq!((read.cards.len(), lost(&read, "card without END")), (1, 1));
    assert_eq!(read.lost[0].lines, [5]);
    let read = crmg::vcards(format!("BEGIN:VCARD\r\nFN:Trunc\r\n{whole}"));
    assert_eq!((read.cards.len(), lost(&read, "card without END")), (1, 1));
    // a broken line
    let read = crmg::vcards(card(
        "FN:Kim\r\nthis line is broken\r\nTEL:+41790000003\r\n",
    ));
    assert_eq!(read.cards.len(), 1);
    assert_eq!(lost(&read, "broken line"), 1);
    assert_eq!(read.lost[0].lines, [4]);
    // the wrong encoding: kept, and said
    let mut latin = b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:J".to_vec();
    latin.push(0xfc);
    latin.extend_from_slice(b"rg\r\nEND:VCARD\r\n");
    let read = crmg::vcards(&latin);
    assert!(read.cards[0].to_string().contains("J\u{fc}rg"));
    assert_eq!(lost(&read, "not UTF-8, read as Latin-1"), 1);
    let utf16: Vec<u8> = card("FN:Kim\r\n")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let read = crmg::vcards(&utf16);
    assert!(read.cards.is_empty() && read.refused > 0, "{read:?}");
    // too large
    let big = card(&format!("NOTE:{}\r\n", "x".repeat(crmg::MAX_CARD_BYTES)));
    let read = crmg::vcards(big + &whole);
    assert_eq!((read.cards.len(), lost(&read, "card too large")), (1, 1));
}

#[test]
fn an_embedded_agent_card_does_not_take_the_outer_one() {
    let text = "BEGIN:VCARD\r\nVERSION:2.1\r\nFN:Outer One\r\nAGENT:\r\nBEGIN:VCARD\r\nVERSION:2.1\r\nFN:Inner Agent\r\nEND:VCARD\r\nTEL:+41790000004\r\nEND:VCARD\r\n";
    let read = crmg::vcards(text);
    assert_eq!(read.cards.len(), 1, "{:?}", read.lost);
    assert_eq!(read.refused, 0, "{:?}", read.lost);
    let card = read.cards[0].to_string();
    assert!(
        card.contains("Outer One") && card.contains("+41790000004"),
        "{card}"
    );
    assert!(!card.contains("Inner Agent"), "{card}");
    assert_eq!(lost(&read, "embedded card (AGENT) not carried over"), 1);
    assert_eq!(read.lost[0].lines, [5]);
    // the original is the whole card
    assert!(read.originals[0].contains("Inner Agent"));
    // an agent card without an end
    let read = crmg::vcards("BEGIN:VCARD\r\nAGENT:\r\nBEGIN:VCARD\r\nFN:x\r\n");
    assert_eq!((read.cards.len(), lost(&read, "card without END")), (0, 1));
}

#[test]
fn each_card_says_where_its_text_is() {
    let text = format!(
        "\u{feff}junk\r\n{}{}",
        card("FN:One\r\n"),
        card("FN:Two\r\n")
    );
    let mut spans = Vec::new();
    let report = crmg::for_each_card(text.as_bytes(), |found| {
        spans.push((found.range, found.original));
    });
    assert_eq!((report.refused, spans.len()), (1, 2));
    for (range, original) in spans {
        let there = &text[range];
        assert!(
            there.starts_with("BEGIN:VCARD") && there.ends_with("END:VCARD"),
            "{there}"
        );
        assert_eq!(there.replace('\r', ""), original.replace('\r', ""));
    }
}

/// Time and peak memory of a file of 50 MB.
#[test]
#[ignore = "a measurement: run it on a release build"]
fn a_file_of_50_mb() {
    let mut text = String::new();
    let mut cards = 0;
    while text.len() < 50 << 20 {
        text += &card(&format!(
            "UID:c-{cards}\r\nFN:Person Number{cards}\r\nEMAIL:p{cards}@example.net\r\nTEL:+4144{cards:07}\r\nNOTE:made up and repeated to give the card an ordinary size\r\n"
        ));
        cards += 1;
    }
    let start = std::time::Instant::now();
    // one at a time, nothing kept, as a reader that filters would; CRMG_KEEP=1 keeps all, as `vcards` does
    let (taken, lost) = if std::env::var("CRMG_KEEP").is_ok_and(|v| v == "1") {
        let read = crmg::vcards(&text);
        (read.cards.len(), read.lost.len())
    } else {
        let mut taken = 0;
        let report = crmg::for_each_card(text.as_bytes(), |_| taken += 1);
        (taken, report.lost.len())
    };
    let took = start.elapsed();
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let peak = status.lines().find(|l| l.starts_with("VmHWM")).unwrap();
    println!(
        "{cards} cards, {} MB: {took:?}, {peak} (the input included)",
        text.len() >> 20
    );
    assert_eq!((taken, lost), (cards, 0));
}
