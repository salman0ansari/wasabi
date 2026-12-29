//! Shared contacts: what a message's vCards say. All of it is untrusted, so
//! only plain names and numbers are taken, with counts and lengths capped.
use waproto::protobuf::MessageField;
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;

use crate::model::{Kind, Phone, SharedContact};
use crate::store::{Member, Store};

const MAX_CONTACTS: usize = 100;
const MAX_PHONES: usize = 6;
const NAME: usize = 100;
const NUMBER: usize = 40;
/// How much of one vCard is looked at, and the longest property kept.
const SCAN: usize = 1 << 20;
const LINE: usize = 2048;

/// The contacts a message shares. Empty for any other message.
pub(super) fn shared(message: &wa::Message) -> Vec<SharedContact> {
    let base = message.get_base_message();
    if let Some(m) = base.contact_message.as_option() {
        vec![card(m.vcard.as_deref(), m.display_name.as_deref())]
    } else if let Some(m) = base.contacts_array_message.as_option() {
        m.contacts
            .iter()
            .take(MAX_CONTACTS)
            .map(|c| card(c.vcard.as_deref(), c.display_name.as_deref()))
            .collect()
    } else {
        Vec::new()
    }
}

/// A message sharing `people`. `None` if any of them has no phone number to
/// share, or there are none or too many.
fn message(people: &[Member]) -> Option<wa::Message> {
    if people.is_empty() || people.len() > MAX_CONTACTS {
        return None;
    }
    let mut cards = people.iter().map(written).collect::<Option<Vec<_>>>()?;
    let mut message = wa::Message::default();
    if cards.len() == 1 {
        message.contact_message = MessageField::some(cards.remove(0));
    } else {
        let mut list = wa::message::ContactsArrayMessage::default();
        list.display_name = Some(format!("{} contacts", cards.len()));
        list.contacts = cards;
        message.contacts_array_message = MessageField::some(list);
    }
    Some(message)
}

/// One person's vCard, in WhatsApp's own form.
fn written(person: &Member) -> Option<wa::message::ContactMessage> {
    let digits = person.jid.strip_suffix("@s.whatsapp.net")?;
    if !(5..=20).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut name = plain(&person.name, NAME);
    if name.is_empty() {
        name = format!("+{digits}");
    }
    let mut value = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '\\' | ';' | ',') {
            value.push('\\');
        }
        value.push(c);
    }
    let mut card = wa::message::ContactMessage::default();
    card.vcard = Some(format!(
        "BEGIN:VCARD\nVERSION:3.0\nN:;{value};;;\nFN:{value}\n\
         TEL;type=CELL;waid={digits}:+{digits}\nEND:VCARD"
    ));
    card.display_name = Some(name);
    Some(card)
}

/// Put `people` in the outbox for `chat`, or say why not.
pub(super) fn queue(
    store: &mut Store,
    chat: &str,
    people: &[Member],
    id: &str,
    now: i64,
) -> Result<(), String> {
    if chat.ends_with("@newsletter") || chat == crate::store::STATUS {
        return Err("Contacts can only go to a chat or group.".into());
    }
    let message = message(people).ok_or("Couldn't share these contacts.")?;
    let names = summary(&shared(&message)).unwrap_or_default();
    let bytes = waproto::protobuf::Message::encode_to_vec(&message);
    store
        .write(|w| w.queue_composed(chat, id, Kind::Contact, &names, now, &bytes))
        .map_err(|e| {
            log::warn!("could not queue contacts: {e:#}");
            "Couldn't save the message. Try again.".to_owned()
        })
}

/// The names in one line: "Asha", "Asha and Ravi", "Asha, Ravi and 3 others".
pub fn summary(contacts: &[SharedContact]) -> Option<String> {
    Some(match contacts {
        [] => return None,
        [a] => a.name.clone(),
        [a, b] => format!("{} and {}", a.name, b.name),
        [a, b, rest @ ..] => {
            let others = if rest.len() == 1 { "other" } else { "others" };
            format!("{}, {} and {} {others}", a.name, b.name, rest.len())
        }
    })
}

/// One line of plain text: no control or direction characters, one space
/// between words.
fn plain(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut length = 0;
    for word in s.split(|c: char| c.is_whitespace() || c.is_control()) {
        let word = word.chars().filter(|&c| {
            !matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}' | '\u{feff}')
        });
        for (at, c) in word.enumerate() {
            if length >= max {
                return out;
            }
            if at == 0 && !out.is_empty() {
                out.push(' ');
                length += 1;
            }
            out.push(c);
            length += 1;
        }
    }
    out
}

/// A contact from its vCard, named by FN, else N, else what the message
/// calls it, else its number.
fn card(vcard: Option<&str>, display_name: Option<&str>) -> SharedContact {
    let (mut full, mut parts) = (String::new(), String::new());
    let mut phones: Vec<Phone> = Vec::new();
    for line in properties(vcard.unwrap_or_default()) {
        let Some((head, value)) = split_property(&line) else {
            continue;
        };
        let mut params = head.split(';');
        let name = params.next().unwrap_or_default();
        // `item1.TEL`: the part before the dot only groups properties.
        let name = name.rsplit('.').next().unwrap_or_default().trim();
        let params: Vec<&str> = params.collect();
        let value = if quoted_printable(head) {
            decode_quoted_printable(value)
        } else {
            value.to_owned()
        };
        if name.eq_ignore_ascii_case("END") {
            break;
        } else if name.eq_ignore_ascii_case("FN") && full.is_empty() {
            full = plain(&unescape(&value), NAME);
        } else if name.eq_ignore_ascii_case("N") && parts.is_empty() {
            // Family;Given;Middle;Prefix;Suffix
            let f = fields(&value);
            let ordered: Vec<&str> = [3, 1, 2, 0, 4]
                .iter()
                .filter_map(|&i| f.get(i).map(String::as_str))
                .collect();
            parts = plain(&ordered.join(" "), NAME);
        } else if name.eq_ignore_ascii_case("TEL") && phones.len() < MAX_PHONES {
            let number = number(&value);
            let waid = params.iter().find_map(|p| {
                let (key, id) = p.split_once('=')?;
                let id = id.trim_matches('"');
                (key.trim().eq_ignore_ascii_case("waid")
                    && (5..=20).contains(&id.len())
                    && id.bytes().all(|b| b.is_ascii_digit()))
                .then(|| id.to_owned())
            });
            if let Some(number) = number
                && !phones.iter().any(|p| p.number == number)
            {
                phones.push(Phone { number, waid });
            }
        }
    }
    let name = [full, parts, plain(display_name.unwrap_or_default(), NAME)]
        .into_iter()
        .find(|n| !n.is_empty())
        .or_else(|| phones.first().map(|p| p.number.clone()))
        .unwrap_or_else(|| "Unnamed contact".to_owned());
    SharedContact { name, phones }
}

/// A phone number as written, if it is one.
fn number(value: &str) -> Option<String> {
    let value = value.trim();
    let value = value
        .get(..4)
        .filter(|s| s.eq_ignore_ascii_case("tel:"))
        .map_or(value, |_| &value[4..]);
    let value = plain(value, NUMBER + 1);
    (value.len() <= NUMBER
        && value.bytes().any(|b| b.is_ascii_digit())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || b"+ ()-./*#".contains(&b)))
    .then_some(value)
}

/// At most `max` bytes, ending between characters.
fn cut(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Properties with their folded lines joined. Embedded pictures and sounds
/// are stepped over, not copied.
fn properties(vcard: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Whether continuation lines belong to the last property kept.
    let mut keeping = false;
    for line in cut(vcard, SCAN).split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let folded = line.starts_with([' ', '\t']);
        let soft = keeping
            && out
                .last()
                .is_some_and(|l| l.ends_with('=') && quoted_printable(l));
        if folded || soft {
            if keeping && let Some(last) = out.last_mut() {
                let more = if folded { &line[1..] } else { line };
                if soft {
                    last.pop();
                }
                last.push_str(cut(more, LINE.saturating_sub(last.len())));
            }
            continue;
        }
        let name = line.split([':', ';']).next().unwrap_or_default();
        let name = name.rsplit('.').next().unwrap_or_default();
        keeping = ["FN", "N", "TEL", "END"]
            .iter()
            .any(|n| name.trim().eq_ignore_ascii_case(n));
        if keeping {
            out.push(cut(line, LINE).to_owned());
            if out.len() >= 64 {
                break;
            }
        }
    }
    out
}

/// Name and parameters, then value: split at the first colon outside quotes.
fn split_property(line: &str) -> Option<(&str, &str)> {
    let mut quoted = false;
    let at = line.bytes().position(|b| {
        quoted ^= b == b'"';
        b == b':' && !quoted
    })?;
    Some((&line[..at], &line[at + 1..]))
}

fn quoted_printable(head: &str) -> bool {
    head.split(':')
        .next()
        .unwrap_or_default()
        .split(';')
        .any(|p| {
            p.eq_ignore_ascii_case("ENCODING=QUOTED-PRINTABLE")
                || p.eq_ignore_ascii_case("QUOTED-PRINTABLE")
        })
}

fn decode_quoted_printable(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |i: usize| bytes.get(i).and_then(|&b| (b as char).to_digit(16));
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'=', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            (b, ..) => {
                out.push(b);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A structured value's `;` separated fields, unescaped.
fn fields(value: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        let last = out.last_mut().expect("never empty");
        match c {
            '\\' => match chars.next() {
                Some('n' | 'N') => last.push('\n'),
                Some(c) => last.push(c),
                None => {}
            },
            ';' => out.push(String::new()),
            c => last.push(c),
        }
    }
    out
}

fn unescape(value: &str) -> String {
    fields(value).join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone(number: &str, waid: Option<&str>) -> Phone {
        Phone {
            number: number.into(),
            waid: waid.map(str::to_owned),
        }
    }

    #[test]
    fn reads_whatsapps_own_form() {
        let c = card(
            Some(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Sharma;Asha;;;\r\nFN:Asha Sharma\r\n\
                 item1.TEL;waid=919812345678:+91 98123 45678\r\nitem1.X-ABLabel:Mobile\r\n\
                 TEL;type=HOME:(011) 2345-6789\r\nTEL:+91 98123 45678\r\nEND:VCARD",
            ),
            Some("ignored"),
        );
        assert_eq!(c.name, "Asha Sharma");
        assert_eq!(
            c.phones,
            [
                phone("+91 98123 45678", Some("919812345678")),
                phone("(011) 2345-6789", None),
            ]
        );
    }

    #[test]
    fn names_fall_back() {
        let n = |v: &str, d: Option<&str>| card(Some(v), d).name;
        assert_eq!(n("N:Rao;Meera;K;Dr.;Jr", None), "Dr. Meera K Rao Jr");
        assert_eq!(n("FN:\nN:;;;;", Some(" Shop ")), "Shop");
        assert_eq!(n("TEL:+1 555 0100", Some("")), "+1 555 0100");
        assert_eq!(n("", None), "Unnamed contact");
        assert_eq!(card(None, Some("Ravi")).name, "Ravi");
    }

    #[test]
    fn folding_escapes_and_quoted_printable() {
        let c = card(
            Some("FN:A very\r\n  long\r\n\t name\\, with\\nbreaks\\; here"),
            None,
        );
        assert_eq!(c.name, "A very long name, with breaks; here");
        let c = card(
            Some(
                "FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:=E0=A4=86=\r\n=E0=A4=B6=E0=A4=BE\r\n\
                 TEL:tel:+1-555-0100",
            ),
            None,
        );
        assert_eq!(c.name, "आशा");
        assert_eq!(c.phones, [phone("+1-555-0100", None)]);
    }

    #[test]
    fn junk_is_harmless() {
        for junk in [
            "garbage",
            ":",
            ";;;:::",
            "TEL:call me",
            "TEL:<script>1</script>",
            "TEL;waid=12x45:abc",
            "FN;x=\"unclosed:Name",
            " leading fold\n\tmore",
            "FN;ENCODING=QUOTED-PRINTABLE:=ZZ=\n",
        ] {
            let c = card(Some(junk), Some("D"));
            assert!(c.phones.is_empty(), "{junk:?}: {c:?}");
        }
        let c = card(Some("TEL;waid=abc:+1 555"), None);
        assert_eq!(c.phones, [phone("+1 555", None)]);
        let c = card(Some("FN:\u{202e}evil\u{0}name"), None);
        assert_eq!(c.name, "evil name");
    }

    #[test]
    fn large_input_is_bounded() {
        let started = std::time::Instant::now();
        let photo = format!(
            "PHOTO;ENCODING=b;TYPE=JPEG:{}\r\n{}FN:After\r\nTEL:123456\r\n",
            "A".repeat(100_000),
            " AAAAAAAA\r\n".repeat(20_000),
        );
        let c = card(Some(&photo), None);
        assert_eq!((c.name.as_str(), c.phones.len()), ("After", 1));
        let many: String = (0..100_000).map(|n| format!("TEL:{n}\n")).collect();
        assert_eq!(card(Some(&many), None).phones.len(), MAX_PHONES);
        let long = format!("FN:{}", "é".repeat(1500));
        assert_eq!(card(Some(&long), None).name.chars().count(), NAME);
        let huge = format!("FN:{}", "é ".repeat(2_000_000));
        card(Some(&huge), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    fn one(name: &str) -> wa::message::ContactMessage {
        let mut c = wa::message::ContactMessage::default();
        c.display_name = Some(name.into());
        c.vcard = Some(format!(
            "BEGIN:VCARD\nFN:{name}\nTEL:+1 555 0100\nEND:VCARD"
        ));
        c
    }

    #[test]
    fn single_multiple_and_wrapped_messages() {
        use waproto::protobuf::MessageField;
        let mut single = wa::Message::default();
        single.contact_message = MessageField::some(one("Asha"));
        assert_eq!(summary(&shared(&single)).as_deref(), Some("Asha"));
        assert_eq!(shared(&single)[0].phones, [phone("+1 555 0100", None)]);

        let mut list = wa::message::ContactsArrayMessage::default();
        list.contacts = ["Asha", "Ravi"].map(one).to_vec();
        let mut array = wa::Message::default();
        array.contacts_array_message = MessageField::some(list.clone());
        assert_eq!(summary(&shared(&array)).as_deref(), Some("Asha and Ravi"));
        list.contacts.push(one("Meera"));
        array.contacts_array_message = MessageField::some(list.clone());
        assert_eq!(
            summary(&shared(&array)).as_deref(),
            Some("Asha, Ravi and 1 other")
        );
        list.contacts.push(one("John"));
        array.contacts_array_message = MessageField::some(list);
        assert_eq!(
            summary(&shared(&array)).as_deref(),
            Some("Asha, Ravi and 2 others")
        );

        let mut envelope = wa::message::FutureProofMessage::default();
        envelope.message = MessageField::some(single.clone());
        let mut ephemeral = wa::Message::default();
        ephemeral.ephemeral_message = MessageField::some(envelope);
        let mut sent = wa::message::DeviceSentMessage::default();
        sent.message = MessageField::some(ephemeral.clone());
        let mut mine = wa::Message::default();
        mine.device_sent_message = MessageField::some(sent);
        for wrapped in [ephemeral, mine] {
            assert_eq!(shared(&wrapped), shared(&single));
        }
        assert_eq!(summary(&shared(&wa::Message::default())), None);
    }

    /// Live and history messages are stored under the names they share, and
    /// rows stored without one get it from their bytes when read.
    fn person(jid: &str, name: &str) -> Member {
        Member {
            jid: jid.into(),
            name: name.into(),
        }
    }

    #[test]
    fn what_is_written_reads_back() {
        let odd = person("15550100@s.whatsapp.net", "Asha; \"R\\D\", Ltd\nEND:VCARD");
        let sent = message(std::slice::from_ref(&odd)).unwrap();
        let read = shared(&sent);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].name, "Asha; \"R\\D\", Ltd END:VCARD");
        assert_eq!(read[0].phones, [phone("+15550100", Some("15550100"))]);

        let several = [odd, person("15550101@s.whatsapp.net", "")];
        let read = shared(&message(&several).unwrap());
        assert_eq!(read[1].name, "+15550101");
        assert_eq!(read.len(), 2);

        assert!(message(&[]).is_none());
        // No phone number is known for a linked id.
        assert!(message(&[person("999999@lid", "Ravi")]).is_none());
    }

    #[test]
    fn contacts_wait_in_the_outbox_ready_to_send() {
        let chat = "1@s.whatsapp.net";
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        let people = [person("15550100@s.whatsapp.net", "Asha")];
        queue(&mut db, chat, &people, "one", 5).unwrap();
        assert!(queue(&mut db, crate::store::STATUS, &people, "two", 6).is_err());

        let shown = db.messages(chat, None, 10).unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].kind, Kind::Contact);
        assert_eq!(shown[0].body.as_deref(), Some("Asha"));
        assert_eq!(shown[0].details.contacts.len(), 1);

        let waiting = db.write(|w| w.outbox_pending()).unwrap();
        // Not a file: nothing to upload.
        assert!(waiting[0].media.is_none());
        let ready = super::super::stored_ready(waiting[0].response.as_deref().unwrap()).unwrap();
        assert!(ready.contact_message.is_set());
    }

    #[test]
    fn stored_messages_show_their_contacts() {
        let chat = "1@s.whatsapp.net";
        let mut list = wa::message::ContactsArrayMessage::default();
        list.contacts = ["Asha", "Ravi"].map(one).to_vec();
        let mut array = wa::Message::default();
        array.contacts_array_message = MessageField::some(list);
        let mut single = wa::Message::default();
        single.contact_message = MessageField::some(one("Meera"));

        let mut db = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
        db.write(|w| {
            for (id, m, live) in [("live", &single, true), ("history", &array, false)] {
                super::super::apply_content(
                    w,
                    chat,
                    chat,
                    false,
                    id,
                    if live { 1 } else { 2 },
                    m,
                    crate::model::Status::Delivered,
                    live,
                )?;
            }
            w.insert_message(&crate::store::NewMessage {
                chat_jid: chat.into(),
                sender_jid: chat.into(),
                msg_id: "old".into(),
                from_me: false,
                ts: 3,
                kind: Kind::Contact,
                body: None,
                status: crate::model::Status::Delivered,
                count_unread: false,
                quote: None,
                forwarded: false,
                raw: Some(waproto::protobuf::Message::encode_to_vec(&array)),
            })?;
            Ok(())
        })
        .unwrap();
        let shown: Vec<_> = db
            .messages(chat, None, 10)
            .unwrap()
            .into_iter()
            .map(|m| (m.kind, m.body.unwrap(), m.details.contacts.len()))
            .collect();
        assert_eq!(
            shown,
            [
                (Kind::Contact, "Meera".into(), 1),
                (Kind::Contact, "Asha and Ravi".into(), 2),
                (Kind::Contact, "Asha and Ravi".into(), 2),
            ]
        );
        assert_eq!(
            crate::store::preview(Kind::Contact, Some("Meera")),
            "Contact: Meera"
        );
    }
}
