//! Cast senders can browse for an application before opening CastV2.
//! The existing desktop/native advertiser owns the base SRV, TXT and address
//! records. Answer only app subtype PTR questions pointing at those instances.
use hickory_proto::{
    op::{Message, MessageType, OpCode},
    rr::{rdata::PTR, DNSClass, Name, RData, Record, RecordType},
};
use socket2::{Domain, Socket, Type};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
};
use tokio::net::UdpSocket;

const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
const BASE: &str = "_googlecast._tcp.local.";
const TTL: u32 = 30;

pub(crate) fn listen(ip: Ipv4Addr) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    socket.set_reuse_address(true)?;
    #[cfg(target_vendor = "apple")]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, GROUP.port()).into())?;
    socket.join_multicast_v4(GROUP.ip(), &ip)?;
    socket.set_multicast_if_v4(&ip)?;
    socket.set_multicast_ttl_v4(255)?;
    socket.set_nonblocking(true)?;
    UdpSocket::from_std(socket.into())
}

pub(crate) async fn receive(socket: &Option<UdpSocket>, buf: &mut [u8]) -> io::Result<usize> {
    let Some(socket) = socket else {
        return std::future::pending().await;
    };
    let (n, from) = socket.recv_from(buf).await?;
    Ok(if from.port() == GROUP.port() { n } else { 0 })
}

pub(crate) fn respond<'a>(
    socket: &UdpSocket,
    packet: &[u8],
    instances: impl Iterator<Item = &'a str>,
    supports: impl Fn(&str) -> bool,
) {
    if let Some(reply) = answer(packet, instances, supports) {
        let _ = socket.try_send_to(&reply, GROUP.into());
    }
}

fn answer<'a>(
    packet: &[u8],
    instances: impl Iterator<Item = &'a str>,
    supports: impl Fn(&str) -> bool,
) -> Option<Vec<u8>> {
    let query = Message::from_vec(packet).ok()?;
    if query.metadata.message_type != MessageType::Query || query.metadata.op_code != OpCode::Query
    {
        return None;
    }
    let mut reply = Message::new(0, MessageType::Response, OpCode::Query);
    reply.metadata.authoritative = true;
    let suffix = Name::from_ascii(format!("_sub.{BASE}")).ok()?;
    let targets: Vec<_> = instances
        .filter_map(|instance| Name::from_ascii(format!("{instance}.{BASE}")).ok())
        .collect();
    for q in &query.queries {
        if q.query_type != RecordType::PTR
            || q.query_class != DNSClass::IN
            || q.name.base_name() != suffix
        {
            continue;
        }
        let Some(label) = q.name.iter().next() else {
            continue;
        };
        if label.len() != 9 || label[0] != b'_' || !label[1..].iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        let id = std::str::from_utf8(&label[1..]).ok()?.to_ascii_uppercase();
        if !supports(&id) {
            continue;
        }
        for target in &targets {
            let record = Record::from_rdata(q.name.clone(), TTL, RData::PTR(PTR(target.clone())));
            if !reply.answers.contains(&record)
                && !query
                    .answers
                    .iter()
                    .any(|known| known.ttl >= TTL / 2 && known == &record)
            {
                reply.answers.push(record);
            }
        }
    }
    if reply.answers.is_empty() {
        return None;
    }
    reply.to_vec().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::op::Query;

    fn browse(name: &str) -> Message {
        let mut query = Message::query();
        query.add_query(Query::query(
            Name::from_ascii(name).unwrap(),
            RecordType::PTR,
        ));
        query
    }

    fn discover(query: &Message) -> Option<Message> {
        let bytes = answer(
            &query.to_vec().unwrap(),
            ["Player-One", "Player-Two"].into_iter(),
            |id| id == "A0B1C2D3",
        )?;
        Some(Message::from_vec(&bytes).unwrap())
    }

    #[test]
    fn subtype_points_to_live_instances_and_suppresses_known_answers() {
        let mut q = browse("_a0B1c2D3._sub._googlecast._tcp.local.");
        let response = discover(&q).unwrap();
        assert_eq!(response.metadata.message_type, MessageType::Response);
        assert!(response.metadata.authoritative);
        assert_eq!(response.answers.len(), 2);
        for (i, name) in ["Player-One", "Player-Two"].iter().enumerate() {
            assert_eq!(response.answers[i].name, q.queries[0].name);
            assert_eq!(
                response.answers[i].data,
                RData::PTR(PTR(Name::from_ascii(format!("{name}.{BASE}")).unwrap()))
            );
        }
        q.add_answer(response.answers[0].clone());
        assert_eq!(discover(&q).unwrap().answers, response.answers[1..]);
        q.answers[0].ttl = 1;
        assert_eq!(discover(&q).unwrap().answers.len(), 2);
        assert!(discover(&response).is_none());
    }

    #[test]
    fn ignores_base_and_unavailable_or_unrelated_services() {
        for name in [
            BASE,
            "_DEADBEEF._sub._googlecast._tcp.local.",
            "_A0B1C2D3._sub._http._tcp.local.",
            "_not-an-id._sub._googlecast._tcp.local.",
        ] {
            assert!(discover(&browse(name)).is_none());
        }
    }
}
