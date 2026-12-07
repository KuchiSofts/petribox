//! The guest's DNS server at 10.0.2.3. Questions for IPv4 addresses are
//! answered through the host's resolver, except names only the local
//! network knows, which get NXDOMAIN; everything else gets an empty answer. Queries come from the guest and are untrusted: anything odd gets
//! FORMERR, and name compression in a query is refused.
use std::net::Ipv4Addr;

/// How long the guest may keep an answer.
pub const TTL_SECONDS: u32 = 60;
/// At most this many addresses go in one answer, so that a reply with the
/// longest name still fits in 512 bytes.
const MAX_ANSWERS: usize = 8;
const MAX_NAME: usize = 255;
const TYPE_A: u16 = 1;
const CLASS_IN: u16 = 1;
const NOERROR: u8 = 0;
const FORMERR: u8 = 1;
const NXDOMAIN: u8 = 3;
const NOTIMP: u8 = 4;

/// The reply to one DNS query, or `None` when the bytes are not a query at
/// all (too short to carry an id, or already a response).
pub fn answer(query: &[u8], resolve: &dyn Fn(&str) -> Vec<Ipv4Addr>) -> Option<Vec<u8>> {
    if query.len() < 12 || query[2] & 0x80 != 0 {
        return None;
    }
    let id = [query[0], query[1]];
    let recursion = query[2] & 0x01;
    let bare = |rcode: u8| header(id, recursion, rcode, 0, 0);
    if (query[2] >> 3) & 0x0f != 0 {
        return Some(bare(NOTIMP));
    }
    if u16::from_be_bytes([query[4], query[5]]) != 1 {
        return Some(bare(FORMERR));
    }
    let Some((name, end)) = question_name(query) else {
        return Some(bare(FORMERR));
    };
    let Some(fixed) = query.get(end..end + 4) else {
        return Some(bare(FORMERR));
    };
    let qtype = u16::from_be_bytes([fixed[0], fixed[1]]);
    let qclass = u16::from_be_bytes([fixed[2], fixed[3]]);
    let found = if qtype == TYPE_A && qclass == CLASS_IN && is_local(&name) {
        Some(Vec::new())
    } else if qtype == TYPE_A && qclass == CLASS_IN && !name.is_empty() {
        let mut found = resolve(&name);
        found.truncate(MAX_ANSWERS);
        Some(found)
    } else {
        None
    };
    let rcode = match &found {
        Some(found) if found.is_empty() => NXDOMAIN,
        _ => NOERROR,
    };
    let found = found.unwrap_or_default();
    let mut reply = header(id, recursion, rcode, 1, found.len() as u16);
    reply.extend_from_slice(&query[12..end + 4]);
    for ip in found {
        // The name is a pointer to the question at offset 12.
        reply.extend_from_slice(&[0xc0, 0x0c]);
        reply.extend_from_slice(&TYPE_A.to_be_bytes());
        reply.extend_from_slice(&CLASS_IN.to_be_bytes());
        reply.extend_from_slice(&TTL_SECONDS.to_be_bytes());
        reply.extend_from_slice(&4u16.to_be_bytes());
        reply.extend_from_slice(&ip.octets());
    }
    Some(reply)
}

/// A name only the local network can answer. Windows would ask the LAN for
/// it (LLMNR, NetBIOS, mDNS), with a name the guest chose, so it never goes
/// to the host's resolver.
fn is_local(name: &str) -> bool {
    const LOCAL: [&str; 5] = ["local", "lan", "home.arpa", "internal", "localhost"];
    let name = name.to_ascii_lowercase();
    !name.contains('.')
        || LOCAL
            .iter()
            .any(|zone| name == *zone || name.ends_with(&format!(".{zone}")))
}

/// A reply header: a response, recursion available, no authority records.
fn header(id: [u8; 2], recursion: u8, rcode: u8, questions: u16, answers: u16) -> Vec<u8> {
    let mut h = vec![id[0], id[1], 0x80 | recursion, 0x80 | rcode];
    h.extend_from_slice(&questions.to_be_bytes());
    h.extend_from_slice(&answers.to_be_bytes());
    h.extend_from_slice(&[0, 0, 0, 0]);
    h
}

/// The question's name as dotted text, and where the name ends. Only plain
/// labels of host-name characters are accepted; compression pointers are not.
fn question_name(query: &[u8]) -> Option<(String, usize)> {
    let mut at = 12;
    let mut name = String::new();
    loop {
        let len = *query.get(at)? as usize;
        at += 1;
        if len == 0 {
            return Some((name, at));
        }
        if len > 63 {
            return None;
        }
        let label = query.get(at..at + len)?;
        if !label
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.extend(label.iter().map(|&b| b as char));
        if name.len() > MAX_NAME {
            return None;
        }
        at += len;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testkit::XorShift;
    use std::cell::RefCell;

    pub const TYPE_A: u16 = 1;
    const TYPE_AAAA: u16 = 28;

    /// A standard query with recursion desired and one question.
    pub fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut q = id.to_be_bytes().to_vec();
        q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
        for label in name.split('.') {
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.push(0);
        q.extend_from_slice(&qtype.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        q
    }

    #[test]
    fn local_names_never_reach_the_host_resolver() {
        let never = |name: &str| -> Vec<Ipv4Addr> { panic!("{name} went to the host") };
        for name in [
            "printer",
            "wpad",
            "nas.local",
            "router.lan",
            "box.home.arpa",
            "dc.corp.internal",
            "localhost",
            "x.localhost",
            "NAS.LOCAL",
        ] {
            let reply = answer(&query(9, name, TYPE_A), &never).unwrap();
            assert_eq!(rcode(&reply), NXDOMAIN, "{name}");
        }
        let public = |_: &str| vec![Ipv4Addr::new(93, 184, 215, 14)];
        let reply = answer(&query(9, "example.com", TYPE_A), &public).unwrap();
        assert_eq!(rcode(&reply), NOERROR);
    }

    fn rcode(reply: &[u8]) -> u8 {
        reply[3] & 0x0f
    }

    fn count(reply: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([reply[at], reply[at + 1]])
    }

    /// The addresses in a reply's answer section, with their TTLs.
    pub fn addresses(reply: &[u8]) -> Vec<(Ipv4Addr, u32)> {
        let question_end = 12 + reply[12..].iter().position(|&b| b == 0).unwrap() + 1 + 4;
        let mut at = question_end;
        let mut found = Vec::new();
        for _ in 0..count(reply, 6) {
            assert_eq!(&reply[at..at + 2], &[0xc0, 0x0c], "points at the question");
            let ttl = u32::from_be_bytes(reply[at + 6..at + 10].try_into().unwrap());
            assert_eq!(&reply[at + 10..at + 12], &[0, 4]);
            let ip: [u8; 4] = reply[at + 12..at + 16].try_into().unwrap();
            found.push((Ipv4Addr::from(ip), ttl));
            at += 16;
        }
        assert_eq!(at, reply.len());
        found
    }

    #[test]
    fn an_a_query_is_answered_from_the_resolver() {
        let asked = RefCell::new(Vec::new());
        let resolve = |name: &str| {
            asked.borrow_mut().push(name.to_string());
            vec![Ipv4Addr::new(93, 184, 215, 14), Ipv4Addr::new(1, 1, 1, 1)]
        };
        let reply = answer(&query(0xbeef, "example.com", TYPE_A), &resolve).unwrap();
        assert_eq!(&reply[..2], &[0xbe, 0xef]);
        assert_eq!(reply[2] & 0x80, 0x80, "a response");
        assert_eq!(reply[2] & 0x01, 0x01, "recursion desired is echoed");
        assert_eq!(rcode(&reply), 0);
        assert_eq!((count(&reply, 4), count(&reply, 6)), (1, 2));
        assert_eq!(
            addresses(&reply),
            [
                (Ipv4Addr::new(93, 184, 215, 14), TTL_SECONDS),
                (Ipv4Addr::new(1, 1, 1, 1), TTL_SECONDS)
            ]
        );
        assert_eq!(*asked.borrow(), ["example.com"]);
    }

    #[test]
    fn an_unknown_name_gets_nxdomain() {
        let reply = answer(&query(7, "nothing.invalid", TYPE_A), &|_| Vec::new()).unwrap();
        assert_eq!((rcode(&reply), count(&reply, 6)), (3, 0));
    }

    #[test]
    fn an_aaaa_query_gets_no_answers() {
        let called = RefCell::new(false);
        let resolve = |_: &str| {
            *called.borrow_mut() = true;
            vec![Ipv4Addr::new(1, 1, 1, 1)]
        };
        let reply = answer(&query(9, "example.com", TYPE_AAAA), &resolve).unwrap();
        assert_eq!((rcode(&reply), count(&reply, 6)), (0, 0));
        assert!(!*called.borrow(), "the resolver is not asked");
    }

    #[test]
    fn a_malformed_query_gets_formerr() {
        let never = |_: &str| -> Vec<Ipv4Addr> { panic!("not resolved") };
        let full = query(0x1234, "example.com", TYPE_A);
        let mut compressed = full[..12].to_vec();
        compressed.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1]);
        let mut two_questions = full.clone();
        two_questions[5] = 2;
        let mut long_label = full[..12].to_vec();
        long_label.push(64);
        long_label.extend_from_slice(&[b'a'; 64]);
        long_label.extend_from_slice(&[0, 0, 1, 0, 1]);
        let bad_name = query(0x1234, "exa mple.com", TYPE_A);
        for bad in [
            &full[..full.len() - 3],
            &compressed[..],
            &two_questions[..],
            &long_label[..],
            &bad_name[..],
        ] {
            let reply = answer(bad, &never).expect("a reply");
            assert_eq!(&reply[..2], &[0x12, 0x34]);
            assert_eq!(rcode(&reply), 1, "FORMERR for {bad:?}");
            assert_eq!(count(&reply, 6), 0);
        }
        assert!(answer(&full[..11], &never).is_none(), "too short to answer");
        let mut response = full.clone();
        response[2] |= 0x80;
        assert!(
            answer(&response, &never).is_none(),
            "responses are not answered"
        );
    }

    #[test]
    fn random_dns_queries_never_panic() {
        let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
        let real = query(1, "www.example.com", TYPE_A);
        let resolve = |_: &str| vec![Ipv4Addr::new(8, 8, 8, 8); 40];
        for n in 0..200_000 {
            let q = if n % 2 == 0 {
                rng.bytes(600)
            } else {
                let mut q = real.clone();
                for _ in 0..3 {
                    let at = rng.next() as usize % q.len();
                    q[at] = rng.next() as u8;
                }
                q.truncate(rng.next() as usize % (q.len() + 1));
                q
            };
            if let Some(reply) = answer(&q, &resolve) {
                assert!(reply.len() <= 512, "{}", reply.len());
            }
        }
    }
}
