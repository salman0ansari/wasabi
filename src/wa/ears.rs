//! Who is speaking in a call. The library gives everyone's sound already
//! mixed into one, so it is told from what arrives: each person's sound comes
//! in packets of their own, and a silent microphone sends next to nothing.
//! Only the packets' sizes and numbers are looked at; they are encrypted.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use wacore::voip::demux::{RelayPacketKind, classify_relay_packet, unwrap_group_forwarding_packet};
use wacore::voip::rtp::{parse_rtp_header, rtp_header_byte_length};
use wacore::voip::ssrc::{derive_wasm_participant_ssrc, format_e2e_srtp_participant_id};
use wacore::voip::{PacketDir, PacketTap, TappedFactory};
use wacore::voip_control::transport::{
    RelayEndpointParams, RelayResult, RelayTransportFactory, RelayTransportProvider,
};
use whatsapp_rust::TokioRuntime;
use whatsapp_rust::voip::transport::RelayMediaChannelFactory;

/// The most a packet holds, past its header, when nobody speaks: a silent
/// frame of up to 18 bytes and the short tag that goes with it.
const QUIET: usize = 22;
/// Someone stops speaking when no louder packet came for this long. One comes
/// every 60 ms while they do.
const PAUSE: Duration = Duration::from_millis(400);
/// So many are needed, so that one odd packet isn't taken for a word.
const WORD: u32 = 3;

#[derive(Default)]
struct Stream {
    person: String,
    loud: u32,
    last: Option<Instant>,
}

impl Stream {
    fn speaking(&self, now: Instant) -> bool {
        self.loud >= WORD && self.last.is_some_and(|at| now.duration_since(at) < PAUSE)
    }
}

/// Listens to the packets of the call under way.
#[derive(Default)]
pub(super) struct Ears {
    /// The sound of each device in the call, by its number in the packets.
    streams: Mutex<HashMap<u32, Stream>>,
}

impl Ears {
    fn streams(&self) -> MutexGuard<'_, HashMap<u32, Stream>> {
        self.streams.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The people of a call, each with the address of a device of theirs.
    pub(super) fn listen_to(
        &self,
        call_id: &str,
        people: impl IntoIterator<Item = (String, String)>,
    ) {
        let mut streams = self.streams();
        let mut known = std::mem::take(&mut *streams);
        for (person, device) in people {
            let id = format_e2e_srtp_participant_id(&device);
            let number = derive_wasm_participant_ssrc(call_id, &id, 0);
            let stream = known.remove(&number).unwrap_or_default();
            streams.insert(number, Stream { person, ..stream });
        }
    }

    pub(super) fn forget(&self) {
        self.streams().clear();
    }

    /// Those speaking now, in a steady order.
    pub(super) fn speaking(&self, now: Instant) -> Vec<String> {
        let mut people: Vec<String> = self
            .streams()
            .values()
            .filter(|s| s.speaking(now))
            .map(|s| s.person.clone())
            .collect();
        people.sort();
        people.dedup();
        people
    }

    fn hear(&self, packet: &[u8], now: Instant) {
        let Ok(packet) = unwrap_group_forwarding_packet(packet) else {
            return;
        };
        let packet = packet.payload;
        if classify_relay_packet(packet) != RelayPacketKind::Rtp {
            return;
        }
        let (Some(header), Some(start)) =
            (parse_rtp_header(packet), rtp_header_byte_length(packet))
        else {
            return;
        };
        if let Some(stream) = self.streams().get_mut(&header.ssrc)
            && packet.len().saturating_sub(start) > QUIET
        {
            if !stream.last.is_some_and(|at| now.duration_since(at) < PAUSE) {
                stream.loud = 0;
            }
            stream.loud += 1;
            stream.last = Some(now);
        }
    }
}

impl PacketTap for Ears {
    fn on_packet(&self, dir: PacketDir, data: &[u8]) {
        if dir == PacketDir::Inbound {
            self.hear(data, Instant::now());
        }
    }
}

/// The library's own way to the relay, with [`Ears`] beside it.
pub(super) struct Listening(pub Arc<Ears>);

#[whatsapp_rust::async_trait]
impl RelayTransportProvider for Listening {
    async fn factory(
        &self,
        relay: &RelayEndpointParams,
    ) -> RelayResult<Arc<dyn RelayTransportFactory>> {
        let runtime = Arc::new(TokioRuntime);
        let relay = RelayMediaChannelFactory::new(relay.addr, runtime.clone());
        Ok(Arc::new(TappedFactory::new(
            Arc::new(relay),
            self.0.clone(),
            runtime,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore::voip::rtp::{RtpHeader, encode_rtp_header};

    /// A packet of someone's sound, as long as it would be.
    fn packet(device: &str, bytes: usize) -> Vec<u8> {
        let id = format_e2e_srtp_participant_id(device);
        let mut packet = encode_rtp_header(&RtpHeader {
            marker: false,
            payload_type: 120,
            sequence_number: 1,
            timestamp: 960,
            ssrc: derive_wasm_participant_ssrc("CALL", &id, 0),
            extension_word: None,
            video_extension: None,
        });
        packet.resize(packet.len() + bytes, 0xaa);
        packet
    }

    fn ears() -> Ears {
        let ears = Ears::default();
        let people = [("a@lid", "a:3@lid"), ("b@lid", "b@lid")];
        ears.listen_to("CALL", people.map(|(p, d)| (p.into(), d.into())));
        ears
    }

    #[test]
    fn whoever_sends_more_than_silence_is_speaking() {
        let (ears, start) = (ears(), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        for i in 0..10 {
            ears.hear(&packet("a:3@lid", 90), at(i * 60));
            ears.hear(&packet("b@lid", 5), at(i * 60));
            ears.hear(&packet("stranger@lid", 90), at(i * 60));
        }
        assert_eq!(ears.speaking(at(600)), ["a@lid"]);
        assert!(ears.speaking(at(1200)).is_empty());
    }

    #[test]
    fn one_odd_packet_is_no_word() {
        let (ears, now) = (ears(), Instant::now());
        ears.hear(&packet("a:3@lid", 90), now);
        assert!(ears.speaking(now).is_empty());
        // Nor are a few far apart.
        for i in 1..8 {
            ears.hear(&packet("a:3@lid", 90), now + Duration::from_secs(i));
        }
        assert!(ears.speaking(now + Duration::from_secs(7)).is_empty());
    }

    #[test]
    fn a_forwarded_packet_is_heard_and_rubbish_is_not() {
        let (ears, now) = (ears(), Instant::now());
        for _ in 0..WORD {
            let mut forwarded = vec![0x09, 0x02, 0, 0, 0, 1, 0, 0];
            forwarded.extend(packet("b@lid", 60));
            ears.hear(&forwarded, now);
            for junk in [&[][..], &[0x09], &[0x80], &[0xff; 9]] {
                ears.hear(junk, now);
            }
        }
        assert_eq!(ears.speaking(now), ["b@lid"]);
    }

    #[test]
    fn a_change_of_people_keeps_who_speaks() {
        let (ears, now) = (ears(), Instant::now());
        for _ in 0..WORD {
            ears.hear(&packet("a:3@lid", 90), now);
        }
        let people = [("a@lid", "a:3@lid"), ("c@lid", "c@lid")];
        ears.listen_to("CALL", people.map(|(p, d)| (p.into(), d.into())));
        assert_eq!(ears.speaking(now), ["a@lid"]);
        ears.forget();
        assert!(ears.speaking(now).is_empty());
    }
}
