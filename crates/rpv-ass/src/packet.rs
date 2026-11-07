//! Timed Matroska ASS packets delivered to the streaming renderer.
use crate::parse::parse_int_header;
use crate::{Event, EventKind, parse_text};
use rpv_core::{Packet, Rational};

/// A dialogue with exact packet timing, independent of file centisecond timecodes.
#[derive(Clone, Debug, PartialEq)]
pub struct PacketEvent {
    pub read_order: u32,
    pub start_ms: i64,
    pub end_ms: i64,
    pub event: Event,
}

/// Parses Matroska's `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`.
pub fn parse_packet(packet: &Packet, time_base: Rational) -> Option<PacketEvent> {
    if time_base.num <= 0 || time_base.den <= 0 {
        return None;
    }
    let pts = i128::from(packet.pts?);
    let duration = packet.duration?;
    if duration <= 0 {
        return None;
    }
    let millis = |value: i128| -> Option<i64> {
        let scaled = value
            .checked_mul(i128::from(time_base.num))?
            .checked_mul(1000)?;
        i64::try_from(scaled / i128::from(time_base.den)).ok()
    };
    let start_ms = millis(pts)?;
    let end_ms = millis(pts + i128::from(duration))?;
    if end_ms <= start_ms {
        return None;
    }
    let text = String::from_utf8_lossy(&packet.data);
    let fields: Vec<&str> = text.trim_end_matches(['\r', '\n']).splitn(9, ',').collect();
    if fields.len() != 9 {
        return None;
    }
    let read_order = fields[0].trim().parse().ok()?;
    let event = Event {
        kind: EventKind::Dialogue,
        layer: parse_int_header(fields[1].trim()),
        // File timecodes remain a convenience projection; packet rendering uses exact ms.
        start_cs: (start_ms / 10).clamp(0, i64::from(u32::MAX)) as u32,
        end_cs: (end_ms / 10).clamp(0, i64::from(u32::MAX)) as u32,
        style: fields[2].trim().to_string(),
        name: fields[3].trim().to_string(),
        margin_l: parse_int_header(fields[4].trim()),
        margin_r: parse_int_header(fields[5].trim()),
        margin_v: parse_int_header(fields[6].trim()),
        effect: fields[7].trim().to_string(),
        text: fields[8].to_string(),
        spans: parse_text(fields[8]),
    };
    Some(PacketEvent {
        read_order,
        start_ms,
        end_ms,
        event,
    })
}
