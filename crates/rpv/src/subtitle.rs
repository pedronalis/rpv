#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn srt_accepts_bom_crlf_and_preserves_overlapping_cues() {
        let parsed = parse_srt(
            "\u{feff}1\r\n00:00:01,000 --> 00:00:03,000\r\nOlá\r\n\r\n2\r\n00:00:02,000 --> 00:00:04,000\r\nMundo\r\n",
        );
        assert_eq!(parsed.rejected, 0);
        assert_eq!(parsed.cues.len(), 2);
        assert_eq!(active(&parsed.cues, 2.5), "Olá\nMundo");
        assert_eq!(active(&parsed.cues, 4.0), "");
    }
    #[test]
    fn broken_timecodes_are_rejected_without_discarding_valid_cues() {
        let parsed = parse_srt(
            "1\ninvalid --> 00:00:03,000\nBad\n\n2\n00:00:04,000 --> 00:00:02,000\nBackwards\n\n3\n00:00:05,000 --> 00:00:06,000\n<b>Good</b>\n",
        );
        assert_eq!(parsed.rejected, 2);
        assert_eq!(active(&parsed.cues, 5.5), "Good");
    }
    #[test]
    fn ass_plain_text_discards_tags_and_preserves_commas_and_newlines() {
        assert_eq!(
            ass_text("0,0,Default,,0,0,0,,{\\an8}Hello, world\\NNext"),
            "Hello, world\nNext"
        );
        assert_eq!(
            ass_text("0,0,Default,,0,0,0,,{\\p1}m 0 0 l 20 0{\\p0}Text"),
            "Text"
        );
    }
    #[test]
    fn ass_packets_retain_rich_events_and_the_plain_text_fallback() {
        let packet = rpv_core::Packet {
            stream: 3,
            pts: Some(12_345),
            dts: None,
            duration: Some(417),
            keyframe: true,
            data: b"42,3,Signs,Alice,10,20,30,,{\\an8}Hello, world\\NNext".to_vec(),
        };
        let cue = ass_packet(&packet, rpv_core::Rational { num: 1, den: 1000 }).unwrap();
        assert_eq!((cue.start, cue.end), (12.345, 12.762));
        assert_eq!(cue.text, "Hello, world\nNext");
        let rich = cue.ass.unwrap();
        assert_eq!(rich.read_order, 42);
        assert_eq!(rich.event.layer, 3);
        assert_eq!(rich.event.style, "Signs");
        assert_eq!(rich.event.text, "{\\an8}Hello, world\\NNext");
        assert!(
            parse_srt("1\n00:00:01,000 --> 00:00:02,000\nPlain\n").cues[0]
                .ass
                .is_none()
        );
    }
}

#[derive(Clone, Debug)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub ass: Option<std::sync::Arc<rpv_ass::PacketEvent>>,
}
#[derive(Default)]
pub struct Parsed {
    pub cues: Vec<Cue>,
    pub rejected: usize,
}
fn timestamp(text: &str) -> Option<f64> {
    let text = text.trim();
    let mut fields = text.split([':', ',', '.']);
    let h: u32 = fields.next()?.parse().ok()?;
    let m: u32 = fields.next()?.parse().ok()?;
    let s: u32 = fields.next()?.parse().ok()?;
    let fraction = fields.next()?;
    if fields.next().is_some() || m >= 60 || s >= 60 || fraction.len() != 3 {
        return None;
    }
    let ms: u32 = fraction.parse().ok()?;
    Some(h as f64 * 3600.0 + m as f64 * 60.0 + s as f64 + ms as f64 / 1000.0)
}
fn plain_srt(text: &str) -> String {
    let mut tag = false;
    text.chars()
        .filter(|&c| {
            if c == '<' {
                tag = true;
                false
            } else if c == '>' {
                tag = false;
                false
            } else {
                !tag
            }
        })
        .collect::<String>()
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}
pub fn parse_srt(text: &str) -> Parsed {
    let normalized = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut parsed = Parsed::default();
    for block in normalized.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let mut lines = block.lines();
        let first = lines.next().unwrap_or("");
        let times = if first.contains("-->") {
            first
        } else {
            lines.next().unwrap_or("")
        };
        let range = times
            .split_once("-->")
            .and_then(|(a, b)| Some((timestamp(a)?, timestamp(b.split_whitespace().next()?)?)));
        let Some((start, end)) = range.filter(|(a, b)| b > a) else {
            parsed.rejected += 1;
            continue;
        };
        let text = plain_srt(&lines.collect::<Vec<_>>().join("\n"));
        parsed.cues.push(Cue {
            start,
            end,
            text,
            ass: None,
        });
    }
    parsed.cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    parsed
}
pub fn active(cues: &[Cue], time: f64) -> String {
    cues.iter()
        .filter(|c| c.start <= time && time < c.end)
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
pub fn ass_text(packet: &str) -> String {
    let text = packet.splitn(9, ',').nth(8).unwrap_or(packet);
    let mut result = String::new();
    let mut in_tag = false;
    let mut tag = String::new();
    let mut drawing = false;
    for c in text.chars() {
        if c == '{' {
            in_tag = true;
            tag.clear();
        } else if c == '}' && in_tag {
            in_tag = false;
            for command in tag.split('\\') {
                if let Some(value) = command
                    .strip_prefix('p')
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    drawing = value > 0;
                }
            }
        } else if in_tag {
            tag.push(c);
        } else if !drawing {
            result.push(c);
        }
    }
    result
        .replace("\\N", "\n")
        .replace("\\n", "\n")
        .replace("\\h", "\u{a0}")
}

/// Keeps the complete ASS event alongside the phase-1 plain-text fallback.
pub fn ass_packet(packet: &rpv_core::Packet, time_base: rpv_core::Rational) -> Option<Cue> {
    let event = std::sync::Arc::new(rpv_ass::parse_packet(packet, time_base)?);
    Some(Cue {
        start: event.start_ms as f64 / 1000.0,
        end: event.end_ms as f64 / 1000.0,
        text: ass_text(&String::from_utf8_lossy(&packet.data)),
        ass: Some(event),
    })
}
