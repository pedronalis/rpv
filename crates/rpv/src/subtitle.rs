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
    fn sidecar_text_falls_back_to_windows_1252() {
        assert_eq!(decode_text("Olá “ok”".as_bytes().to_vec()), "Olá “ok”");
        assert_eq!(
            decode_text(b"Ol\xe1, \x93a\xe7\xe3o\x94 \x80".to_vec()),
            "Olá, “ação” €"
        );
    }
    #[test]
    fn broken_timecodes_are_rejected_without_discarding_valid_cues() {
        let parsed = parse_srt(
            "1\ninvalid --> 00:00:03,000\nBad\n\n2\n00:00:04,000 --> 00:00:02,000\nBackwards\n\n3\n00:00:05,000 --> 00:00:06,000\n<b>Good</b>\n",
        );
        assert_eq!(parsed.rejected, 2);
        assert_eq!(active(&parsed.cues, 5.5), "Good");
        assert_eq!(
            parsed.cues[0].styled_text.as_deref(),
            Some("{\\b1}Good{\\b}")
        );
    }
    #[test]
    fn srt_markup_parses_italics_bold_font_and_escapes() {
        let parsed = parse_srt(
            "1\n00:00:01,000 --> 00:00:03,000\n<i>Este...</i>\n\n2\n00:00:04,000 --> 00:00:06,000\n<b><i>Oi</i></b> <font color=\"#ff8000\" face=\"Open Sans\">mundo</font><br/>a &lt; b &amp; c < 3\n\n3\n00:00:07,000 --> 00:00:09,000\n{\\an8}Topo <i>sim</i>\n",
        );
        assert_eq!(parsed.cues.len(), 3);
        assert_eq!(parsed.cues[0].text, "Este...");
        assert_eq!(
            parsed.cues[0].styled_text.as_deref(),
            Some("{\\i1}Este...{\\i}")
        );
        assert_eq!(parsed.cues[1].text, "Oi mundo\na < b & c < 3");
        assert_eq!(
            parsed.cues[1].styled_text.as_deref(),
            Some(
                "{\\b1}{\\i1}Oi{\\i}{\\b} {\\c&H0080FF&}{\\fnOpen Sans}mundo{\\c}{\\fn}\\Na < b & c < 3"
            )
        );
        assert_eq!(parsed.cues[2].text, "Topo sim");
        assert_eq!(
            parsed.cues[2].styled_text.as_deref(),
            Some("{\\an8}Topo {\\i1}sim{\\i}")
        );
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

    #[test]
    fn srt_accepts_blank_lines_with_spaces_short_ms_and_utf16_bom() {
        let srt = "1\n00:00:01,5 --> 00:00:02,25\nFirst\n   \t  \n2\n00:00:03,05 --> 00:00:04,500\nSecond\n";
        let parsed = parse_srt(srt);
        assert_eq!(parsed.rejected, 0);
        assert_eq!(parsed.cues.len(), 2);
        assert!((parsed.cues[0].start - 1.5).abs() < 1e-6);
        assert!((parsed.cues[0].end - 2.25).abs() < 1e-6);
        assert!((parsed.cues[1].start - 3.05).abs() < 1e-6);
        assert_eq!(parsed.cues[1].text, "Second");

        // UTF-16 LE BOM
        let mut le = vec![0xff, 0xfe];
        for u in "Olá\n".encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text(le), "Olá\n");
        // UTF-16 BE BOM
        let mut be = vec![0xfe, 0xff];
        for u in "日本語\n".encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(decode_text(be), "日本語\n");
    }

    #[test]
    fn discover_sidecar_finds_ass_lang_suffixes_and_subs_subfolder() {
        let base = std::env::temp_dir().join(format!("rpv-multi-sidecar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let subs = base.join("Subs");
        std::fs::create_dir_all(&subs).unwrap();
        let video = base.join("ep01.mkv");
        std::fs::write(&video, b"").unwrap();
        // Subs/ep01.pt-BR.srt found when no sibling exists
        std::fs::write(
            subs.join("ep01.pt-BR.srt"),
            "1\n00:00:01,000 --> 00:00:02,000\nSubfolder\n",
        )
        .unwrap();
        let found = discover_sidecar(&video).expect("Subs/ sidecar");
        assert_eq!(found.codec, rpv_core::Codec::Srt);
        assert_eq!(found.cues[0].text, "Subfolder");
        // Language-suffixed .vtt beside video beats Subs/
        std::fs::write(
            base.join("ep01.en.vtt"),
            "WEBVTT\n\n00:01.000 --> 00:02.000\nVttLang\n",
        )
        .unwrap();
        let found = discover_sidecar(&video).expect("lang .vtt sidecar");
        assert_eq!(found.codec, rpv_core::Codec::WebVtt);
        assert_eq!(found.cues[0].text, "VttLang");
        // Exact .ass beside video wins with rich ASS cues and preserved header
        std::fs::write(
            base.join("ep01.ass"),
            "[Script Info]\nPlayResX: 1280\nPlayResY: 720\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,40\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,Anime\n",
        )
        .unwrap();
        let found = discover_sidecar(&video).expect("exact .ass sidecar");
        assert_eq!(found.codec, rpv_core::Codec::Ass);
        assert!(found.header.contains("PlayResX: 1280"));
        assert!(!found.header.contains("Dialogue:"));
        assert_eq!(found.cues.len(), 1);
        assert!(found.cues[0].ass.is_some());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ass_sidecar_preserves_plain_text_with_many_commas() {
        let base = std::env::temp_dir().join(format!("rpv-ass-commas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let ass_path = base.join("ep.ass");
        let line = "um, dois, três, quatro, cinco, seis, sete, oito, nove";
        std::fs::write(
            &ass_path,
            format!(
                "[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,40\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.00,Default,Maomao (Ｍ) ,0,0,0,,{line}\n"
            ),
        )
        .unwrap();
        let track = load_sidecar(&ass_path).unwrap();
        assert_eq!(track.cues.len(), 1);
        assert_eq!(track.cues[0].text, line);
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[derive(Clone, Debug)]
pub struct Bitmap {
    pub canvas: [u32; 2],
    pub images: std::sync::Arc<Vec<crate::rich_subtitle::Image>>,
}
#[derive(Clone, Debug)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// SRT inline formatting converted to ASS override tags when markup is present.
    pub styled_text: Option<String>,
    pub ass: Option<std::sync::Arc<rpv_ass::PacketEvent>>,
    pub bitmap: Option<Bitmap>,
    pub webvtt: Option<std::sync::Arc<crate::subtitle_vtt::RubyLayout>>,
}

impl Cue {
    /// Returns plain text for legacy plain-text rendering, lazily stripping ASS tags only when
    /// fallback text was omitted on the rich ASS packet path.
    pub fn plain_text(&self) -> std::borrow::Cow<'_, str> {
        if !self.text.is_empty() {
            std::borrow::Cow::Borrowed(&self.text)
        } else if let Some(ass) = self.ass.as_ref() {
            std::borrow::Cow::Owned(ass_event_text(&ass.event.text))
        } else {
            std::borrow::Cow::Borrowed("")
        }
    }
}
#[derive(Default)]
pub struct Parsed {
    pub cues: Vec<Cue>,
    pub rejected: usize,
}
#[derive(Clone, Debug)]
pub struct SidecarTrack {
    pub codec: rpv_core::Codec,
    pub header: String,
    pub cues: Vec<Cue>,
    pub version: u64,
}

pub fn is_subtitle_path(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|e| {
        matches!(
            e.to_string_lossy().to_ascii_lowercase().as_str(),
            "ass" | "ssa" | "srt" | "vtt" | "idx"
        )
    })
}

fn sidecar_ext_rank(path: &std::path::Path) -> u8 {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("ass") => 0,
        Some("ssa") => 1,
        Some("srt") => 2,
        Some("vtt") => 3,
        Some("idx") => 4,
        _ => 9,
    }
}

/// Discovers an external subtitle beside `video_path`: exact stem match first, then
/// `<stem>.<lang>.<ext>` siblings, then matching files under `Subs/` or `Subtitles/`.
pub fn discover_sidecar(video_path: &std::path::Path) -> Option<SidecarTrack> {
    discover_ordered(video_path, &[]).0
}

pub(crate) fn discover_ordered(
    video_path: &std::path::Path,
    languages: &[String],
) -> (Option<SidecarTrack>, Vec<std::path::PathBuf>) {
    let Some(dir) = video_path.parent() else {
        return Default::default();
    };
    let stem = video_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let mut candidates: Vec<(u8, u8, std::path::PathBuf)> = Vec::new();
    // 1. Exact stem matches beside the video (.ass/.ssa/.srt/.vtt/.idx).
    for ext in ["ass", "ssa", "srt", "vtt", "idx"] {
        let p = video_path.with_extension(ext);
        if p.is_file() {
            candidates.push((0, sidecar_ext_rank(&p), p));
        }
    }
    // 2. Same-directory case-insensitive stem / language-suffix matches (`stem.pt-BR.srt`, etc.).
    let prefix = format!("{stem}.");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() || !is_subtitle_path(&p) {
                continue;
            }
            let Some(fstem) = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
            else {
                continue;
            };
            if fstem == stem {
                candidates.push((0, sidecar_ext_rank(&p), p));
            } else if fstem.starts_with(&prefix) {
                candidates.push((1, sidecar_ext_rank(&p), p));
            }
        }
    }
    // 3. `Subs/` or `Subtitles/` subfolder beside the video (`Subs/<stem>.*` or `Subs/<stem>/*.ext`).
    for sub_dir_name in ["Subs", "subs", "Subtitles", "subtitles"] {
        let sub_dir = dir.join(sub_dir_name);
        if !sub_dir.is_dir() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&sub_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() && is_subtitle_path(&p) {
                    let Some(fstem) = p
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_ascii_lowercase())
                    else {
                        continue;
                    };
                    if fstem == stem || fstem.starts_with(&prefix) {
                        candidates.push((2, sidecar_ext_rank(&p), p));
                    }
                } else if p.is_dir() {
                    let dname = p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_ascii_lowercase())
                        .unwrap_or_default();
                    if dname == stem
                        && let Ok(inner) = std::fs::read_dir(&p)
                    {
                        for sub in inner.flatten() {
                            let sp = sub.path();
                            if sp.is_file() && is_subtitle_path(&sp) {
                                candidates.push((3, sidecar_ext_rank(&sp), sp));
                            }
                        }
                    }
                }
            }
        }
    }
    candidates.sort_by_cached_key(|(group, format, path)| {
        let name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        let suffix = name
            .strip_prefix(&prefix)
            .unwrap_or(if *group == 3 { &name } else { "" });
        let rank = languages
            .iter()
            .position(|lang| {
                suffix
                    .split('.')
                    .any(|part| crate::tracks::canonical(part) == crate::tracks::canonical(lang))
            })
            .unwrap_or(usize::MAX);
        (*group, rank, *format, path.clone())
    });
    candidates.dedup_by(|a, b| a.2 == b.2);
    let mut paths: Vec<_> = candidates.into_iter().map(|(_, _, p)| p).collect();
    for (index, path) in paths.iter().enumerate() {
        if let Ok(track) = load_sidecar(path)
            && !track.cues.is_empty()
        {
            paths.drain(..index);
            return (Some(track), paths);
        }
    }
    Default::default()
}

/// Loads an external subtitle file (`.ass`, `.ssa`, `.srt`, `.vtt`, or `.idx` + sibling `.sub`).
pub fn load_sidecar(path: &std::path::Path) -> rpv_core::Result<SidecarTrack> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "srt" => {
            let bytes = std::fs::read(path)?;
            let parsed = parse_srt(&decode_text(bytes));
            Ok(SidecarTrack {
                codec: rpv_core::Codec::Srt,
                header: String::new(),
                cues: parsed.cues,
                version: 1,
            })
        }
        "ass" | "ssa" => {
            let bytes = std::fs::read(path)?;
            let text = decode_text(bytes);
            let script = rpv_ass::parse_script(&text);
            let mut header = String::new();
            for line in text.lines() {
                let trimmed = line.trim_start_matches([' ', '\t', '\u{feff}']);
                if trimmed
                    .get(..9)
                    .is_some_and(|p| p.eq_ignore_ascii_case("Dialogue:"))
                    || trimmed
                        .get(..8)
                        .is_some_and(|p| p.eq_ignore_ascii_case("Comment:"))
                {
                    continue;
                }
                header.push_str(line);
                header.push('\n');
            }
            let mut cues = Vec::new();
            for (read_order, event) in script.events.into_iter().enumerate() {
                if event.kind != rpv_ass::EventKind::Dialogue {
                    continue;
                }
                let start_ms = i64::from(event.start_cs) * 10;
                let end_ms = i64::from(event.end_cs) * 10;
                if end_ms <= start_ms {
                    continue;
                }
                let plain = ass_event_text(&event.text);
                let packet_event = std::sync::Arc::new(rpv_ass::PacketEvent {
                    read_order: read_order as u32,
                    start_ms,
                    end_ms,
                    event,
                });
                cues.push(Cue {
                    start: start_ms as f64 / 1000.0,
                    end: end_ms as f64 / 1000.0,
                    text: plain,
                    styled_text: None,
                    ass: Some(packet_event),
                    webvtt: None,
                    bitmap: None,
                });
            }
            cues.sort_by(|a, b| a.start.total_cmp(&b.start));
            Ok(SidecarTrack {
                codec: rpv_core::Codec::Ass,
                header,
                cues,
                version: 1,
            })
        }
        "vtt" => {
            let bytes = std::fs::read(path)?;
            let doc = rpv_webvtt::parse_bytes(&bytes)?;
            let sheet = crate::subtitle_vtt::Sheet::new(&doc.styles);
            let mut cues = Vec::new();
            for (order, vtt) in doc.cues.iter().enumerate() {
                if vtt.end_ms <= vtt.start_ms {
                    continue;
                }
                let projection = crate::subtitle_vtt::project_with_sheet(vtt, &doc.regions, &sheet);
                let pkt = rpv_core::Packet {
                    stream: 0,
                    pts: Some(vtt.start_ms as i64),
                    dts: None,
                    duration: Some((vtt.end_ms - vtt.start_ms) as i64),
                    keyframe: true,
                    data: format!("{order},0,Default,,0,0,0,,{}", projection.text).into_bytes(),
                };
                let Some(mut cue) = ass_packet_rich(&pkt, rpv_core::Rational { num: 1, den: 1000 })
                else {
                    continue;
                };
                let event = &mut std::sync::Arc::make_mut(cue.ass.as_mut().unwrap()).event;
                event.spans = projection.spans;
                event.margin_l = projection.margins[0];
                event.margin_r = projection.margins[1];
                event.margin_v = projection.margin_v;
                cue.webvtt = if vtt.settings.vertical.is_none() {
                    crate::subtitle_vtt::RubyLayout::new(
                        cue.ass.as_ref().unwrap(),
                        projection.base_spans,
                        projection.ruby,
                        projection.base_sizing,
                        projection.base_visibility,
                    )
                } else {
                    crate::subtitle_vtt::RubyLayout::new(
                        cue.ass.as_ref().unwrap(),
                        cue.ass.as_ref().unwrap().event.spans.clone(),
                        vec![],
                        projection.sizing,
                        projection.visibility,
                    )
                };
                cue.text = vtt.plain_text();
                cues.push(cue);
            }
            cues.sort_by(|a, b| a.start.total_cmp(&b.start));
            Ok(SidecarTrack {
                codec: rpv_core::Codec::WebVtt,
                header: crate::subtitle_vtt::HEADER.to_owned(),
                cues,
                version: 1,
            })
        }
        "idx" => {
            let idx_bytes = std::fs::read(path)?;
            let idx = rpv_vobsub::Idx::parse(&idx_bytes)?;
            let sub_path = path.with_extension("sub");
            let sub_bytes = std::fs::read(&sub_path).or_else(|_| {
                let upper = path.with_extension("SUB");
                std::fs::read(upper)
            })?;
            let stream_id = idx
                .default_stream()
                .or_else(|| idx.streams.first())
                .map_or(0, |s| s.index);
            let mut sets = rpv_vobsub::decode_idx_sub(&idx, &sub_bytes, stream_id);
            let (w, h) = idx.size.unwrap_or((720, 480));
            let canvas = if w > 0 && h > 0 { [w, h] } else { [720, 480] };
            let mut cues = Vec::new();
            for i in 0..sets.len() {
                let origin = sets[i].pts as f64 / 1000.0;
                let start = origin + f64::from(sets[i].start_display_time) / 1000.0;
                let end = if sets[i].end_display_time > sets[i].start_display_time {
                    origin + f64::from(sets[i].end_display_time) / 1000.0
                } else {
                    sets.get(i + 1)
                        .map_or(start + 5.0, |next| next.pts as f64 / 1000.0)
                };
                let images: Vec<crate::rich_subtitle::Image> = std::mem::take(&mut sets[i].rects)
                    .into_iter()
                    .filter(|r| r.width > 0 && r.height > 0)
                    .map(|r| crate::rich_subtitle::Image {
                        x: r.x as i32,
                        y: r.y as i32,
                        width: r.width,
                        height: r.height,
                        stride: r.width.saturating_mul(4),
                        display: [r.width, r.height],
                        bytes: std::sync::Arc::new(r.rgba),
                        color: 0,
                        format: crate::rich_subtitle::Format::Rgba,
                    })
                    .collect();
                cues.push(Cue {
                    start,
                    end,
                    text: String::new(),
                    styled_text: None,
                    ass: None,
                    webvtt: None,
                    bitmap: Some(Bitmap {
                        canvas,
                        images: std::sync::Arc::new(images),
                    }),
                });
            }
            Ok(SidecarTrack {
                codec: rpv_core::Codec::VobSub,
                header: String::new(),
                cues,
                version: 1,
            })
        }
        _ => Err(rpv_core::Error::Unsupported(format!(
            "unsupported subtitle extension: {ext}"
        ))),
    }
}

fn timestamp(text: &str) -> Option<f64> {
    let text = text.trim();
    let mut fields = text.split([':', ',', '.']);
    let h: u32 = fields.next()?.parse().ok()?;
    let m: u32 = fields.next()?.parse().ok()?;
    let s: u32 = fields.next()?.parse().ok()?;
    let fraction = fields.next()?;
    if fields.next().is_some()
        || m >= 60
        || s >= 60
        || fraction.is_empty()
        || fraction.len() > 3
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let raw: u32 = fraction.parse().ok()?;
    let ms = match fraction.len() {
        1 => raw * 100,
        2 => raw * 10,
        _ => raw,
    };
    Some(h as f64 * 3600.0 + m as f64 * 60.0 + s as f64 + ms as f64 / 1000.0)
}
fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest.find(';').filter(|&i| i <= 12) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn parse_html_color(raw: &str) -> Option<[u8; 3]> {
    let s = raw.trim();
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() == 6 && hex.is_ascii() {
        let b = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        return Some([b(0)?, b(2)?, b(4)?]);
    }
    if s.starts_with('#') && hex.len() == 3 && hex.is_ascii() {
        let n = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|v| v * 17);
        return Some([n(0)?, n(1)?, n(2)?]);
    }
    Some(match s.to_ascii_lowercase().as_str() {
        "white" => [255, 255, 255],
        "black" => [0, 0, 0],
        "red" => [255, 0, 0],
        "green" => [0, 128, 0],
        "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "cyan" | "aqua" => [0, 255, 255],
        "magenta" | "fuchsia" => [255, 0, 255],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "orange" => [255, 165, 0],
        "purple" => [128, 0, 128],
        "teal" => [0, 128, 128],
        "navy" => [0, 0, 128],
        "maroon" => [128, 0, 0],
        "olive" => [128, 128, 0],
        _ => return None,
    })
}

fn html_attr(attrs: &str, name: &str) -> Option<String> {
    let mut rest = attrs.trim();
    while !rest.is_empty() {
        let key_end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let key = &rest[..key_end];
        rest = rest[key_end..].trim_start();
        if !rest.starts_with('=') {
            continue;
        }
        rest = rest[1..].trim_start();
        let (val, next) = if let Some(q) = rest.chars().next().filter(|&c| c == '"' || c == '\'') {
            let after_q = &rest[1..];
            match after_q.find(q) {
                Some(end) => (&after_q[..end], &after_q[end + 1..]),
                None => (after_q, ""),
            }
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(decode_html_entities(val));
        }
        rest = next.trim_start();
    }
    None
}

fn is_valid_html_tag(inside: &str) -> bool {
    let s = inside.strip_prefix('/').unwrap_or(inside);
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let name_end = s
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(s.len());
    s[..name_end]
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':' || c == '.')
}

fn is_srt_ass_block(inside: &str) -> bool {
    let s = inside.trim_start();
    let Some(cmd) = s.strip_prefix('\\') else {
        return false;
    };
    !s.contains('\n')
        && ["an", "a", "i", "b", "u", "s", "fn", "fs", "c", "1c", "pos"]
            .iter()
            .any(|prefix| {
                cmd.strip_prefix(prefix)
                    .is_some_and(|rest| rest.is_empty() || !rest.starts_with(char::is_alphabetic))
            })
}

/// Parses SubRip/SRT text with inline HTML (`<i>`, `<b>`, `<u>`, `<s>`, `<font>`, `<br>`)
/// and common inline ASS overrides (`{\an8}`, `{\i1}`): returns plain text plus ASS-formatted
/// event text when any styling override is present.
pub fn parse_srt_markup(raw: &str) -> (String, Option<String>) {
    let normalized = raw
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut plain = String::with_capacity(normalized.len());
    let mut ass = String::with_capacity(normalized.len());
    let mut has_tags = false;
    let mut i_depth = 0u32;
    let mut b_depth = 0u32;
    let mut u_depth = 0u32;
    let mut s_depth = 0u32;
    let mut font_stack: Vec<(Option<[u8; 3]>, Option<String>)> = Vec::new();

    let push_text = |chunk: &str, plain: &mut String, ass: &mut String| {
        if chunk.is_empty() {
            return;
        }
        let decoded = decode_html_entities(chunk);
        plain.push_str(&decoded);
        ass.push_str(&crate::sub_style::event_text(&decoded));
    };

    let bytes = normalized.as_bytes();
    let mut cursor = 0usize;
    let mut text_start = 0usize;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'<' => {
                if let Some(rel_end) = normalized[cursor + 1..].find('>')
                    && !normalized[cursor + 1..cursor + 1 + rel_end].contains('<')
                    && is_valid_html_tag(&normalized[cursor + 1..cursor + 1 + rel_end])
                {
                    push_text(&normalized[text_start..cursor], &mut plain, &mut ass);
                    let inside = normalized[cursor + 1..cursor + 1 + rel_end].trim();
                    let closing = inside.starts_with('/');
                    let body = inside.trim_start_matches('/').trim_end_matches('/').trim();
                    let split = body.find(char::is_whitespace).unwrap_or(body.len());
                    let tag_name = body[..split].to_ascii_lowercase();
                    let attrs = &body[split..];
                    match (closing, tag_name.as_str()) {
                        (false, "i" | "em") => {
                            i_depth += 1;
                            if i_depth == 1 {
                                ass.push_str("{\\i1}");
                                has_tags = true;
                            }
                        }
                        (true, "i" | "em") => {
                            if i_depth > 0 {
                                i_depth -= 1;
                                if i_depth == 0 {
                                    ass.push_str("{\\i}");
                                    has_tags = true;
                                }
                            }
                        }
                        (false, "b" | "strong") => {
                            b_depth += 1;
                            if b_depth == 1 {
                                ass.push_str("{\\b1}");
                                has_tags = true;
                            }
                        }
                        (true, "b" | "strong") => {
                            if b_depth > 0 {
                                b_depth -= 1;
                                if b_depth == 0 {
                                    ass.push_str("{\\b}");
                                    has_tags = true;
                                }
                            }
                        }
                        (false, "u" | "ins") => {
                            u_depth += 1;
                            if u_depth == 1 {
                                ass.push_str("{\\u1}");
                                has_tags = true;
                            }
                        }
                        (true, "u" | "ins") => {
                            if u_depth > 0 {
                                u_depth -= 1;
                                if u_depth == 0 {
                                    ass.push_str("{\\u}");
                                    has_tags = true;
                                }
                            }
                        }
                        (false, "s" | "del" | "strike") => {
                            s_depth += 1;
                            if s_depth == 1 {
                                ass.push_str("{\\s1}");
                                has_tags = true;
                            }
                        }
                        (true, "s" | "del" | "strike") => {
                            if s_depth > 0 {
                                s_depth -= 1;
                                if s_depth == 0 {
                                    ass.push_str("{\\s}");
                                    has_tags = true;
                                }
                            }
                        }
                        (false, "br") => {
                            plain.push('\n');
                            ass.push_str("\\N");
                        }
                        (false, "font") => {
                            let color = html_attr(attrs, "color")
                                .as_deref()
                                .and_then(parse_html_color);
                            let face = html_attr(attrs, "face")
                                .map(|f| {
                                    f.chars()
                                        .filter(|&c| c != '{' && c != '}' && c != '\\')
                                        .collect::<String>()
                                        .trim()
                                        .to_owned()
                                })
                                .filter(|f| !f.is_empty());
                            if let Some([r, g, b]) = color {
                                ass.push_str(&format!("{{\\c&H{b:02X}{g:02X}{r:02X}&}}"));
                                has_tags = true;
                            }
                            if let Some(face) = &face {
                                ass.push_str(&format!("{{\\fn{face}}}"));
                                has_tags = true;
                            }
                            font_stack.push((color, face));
                        }
                        (true, "font") => {
                            if let Some((had_color, had_face)) = font_stack.pop() {
                                if had_color.is_some() {
                                    match font_stack.iter().rev().find_map(|(c, _)| *c) {
                                        Some([r, g, b]) => ass
                                            .push_str(&format!("{{\\c&H{b:02X}{g:02X}{r:02X}&}}")),
                                        None => ass.push_str("{\\c}"),
                                    }
                                    has_tags = true;
                                }
                                if had_face.is_some() {
                                    match font_stack.iter().rev().find_map(|(_, f)| f.as_deref()) {
                                        Some(face) => ass.push_str(&format!("{{\\fn{face}}}")),
                                        None => ass.push_str("{\\fn}"),
                                    }
                                    has_tags = true;
                                }
                            }
                        }
                        _ => {}
                    }
                    cursor = cursor + 1 + rel_end + 1;
                    text_start = cursor;
                    continue;
                }
                cursor += 1;
            }
            b'{' => {
                if let Some(rel_end) = normalized[cursor + 1..].find('}')
                    && !normalized[cursor + 1..cursor + 1 + rel_end].contains('{')
                    && is_srt_ass_block(&normalized[cursor + 1..cursor + 1 + rel_end])
                {
                    push_text(&normalized[text_start..cursor], &mut plain, &mut ass);
                    ass.push_str(&normalized[cursor..cursor + 1 + rel_end + 1]);
                    has_tags = true;
                    cursor = cursor + 1 + rel_end + 1;
                    text_start = cursor;
                    continue;
                }
                cursor += 1;
            }
            _ => cursor += 1,
        }
    }
    push_text(&normalized[text_start..], &mut plain, &mut ass);
    (plain, has_tags.then_some(ass))
}
/// Sidecar text as written: UTF-8 when it is valid, otherwise Windows-1252, the usual
/// encoding of older Portuguese and Western subtitle files.
pub fn decode_text(mut bytes: Vec<u8>) -> String {
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        bytes.drain(..3);
    } else if bytes.starts_with(&[0xff, 0xfe]) && bytes.len() >= 2 {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    } else if bytes.starts_with(&[0xfe, 0xff]) && bytes.len() >= 2 {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8(bytes).unwrap_or_else(|error| {
        const HIGH: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
        let high: Vec<char> = HIGH.chars().collect();
        error
            .into_bytes()
            .into_iter()
            .map(|b| match b {
                0x80..=0x9f => high[usize::from(b - 0x80)],
                _ => char::from(b),
            })
            .collect()
    })
}

pub fn parse_srt(text: &str) -> Parsed {
    let normalized = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut parsed = Parsed::default();
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in normalized.split('\n') {
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    for block in blocks {
        let mut lines = block.into_iter();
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
        let raw = lines.collect::<Vec<_>>().join("\n");
        let (text, styled_text) = parse_srt_markup(&raw);
        parsed.cues.push(Cue {
            start,
            end,
            text,
            styled_text,
            ass: None,
            webvtt: None,
            bitmap: None,
        });
    }
    parsed.cues.sort_by(|a, b| a.start.total_cmp(&b.start));
    parsed
}
pub fn active(cues: &[Cue], time: f64) -> String {
    cues.iter()
        .filter(|c| c.start <= time && time < c.end)
        .map(|c| c.plain_text())
        .collect::<Vec<_>>()
        .join("\n")
}
pub fn ass_text(packet: &str) -> String {
    ass_event_text(packet.splitn(9, ',').nth(8).unwrap_or(packet))
}
fn ass_event_text(text: &str) -> String {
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
    let text = ass_event_text(&event.event.text);
    Some(Cue {
        start: event.start_ms as f64 / 1000.0,
        end: event.end_ms as f64 / 1000.0,
        text,
        styled_text: None,
        ass: Some(event),
        webvtt: None,
        bitmap: None,
    })
}

/// Parses an ASS packet for the rich subtitle pipeline without eagerly formatting plain fallback text.
pub fn ass_packet_rich(packet: &rpv_core::Packet, time_base: rpv_core::Rational) -> Option<Cue> {
    let event = std::sync::Arc::new(rpv_ass::parse_packet(packet, time_base)?);
    Some(Cue {
        start: event.start_ms as f64 / 1000.0,
        end: event.end_ms as f64 / 1000.0,
        text: String::new(),
        styled_text: None,
        ass: Some(event),
        webvtt: None,
        bitmap: None,
    })
}

pub(crate) fn push_cue(cues: &mut Vec<Cue>, cue: Cue, time: f64) {
    if cue.bitmap.is_some() {
        for old in cues
            .iter_mut()
            .filter(|c| c.bitmap.is_some() && c.end > cue.start)
        {
            old.end = cue.start;
        }
    }
    cues.push(cue);
    prune(cues, time);
}
pub(crate) fn prune(cues: &mut Vec<Cue>, time: f64) {
    cues.retain(|c| {
        c.end
            > if c.bitmap.is_some() {
                time
            } else {
                time - 120.0
            }
    });
    loop {
        let bitmaps: Vec<_> = cues
            .iter()
            .enumerate()
            .filter_map(|(index, c)| {
                c.bitmap.as_ref().map(|b| {
                    (
                        index,
                        c.start,
                        b.images.iter().map(|i| i.bytes.len()).sum::<usize>(),
                    )
                })
            })
            .collect();
        let bytes: usize = bitmaps.iter().map(|b| b.2).sum();
        if bytes <= 64 * 1024 * 1024 && bitmaps.len() <= 64 {
            break;
        }
        if let Some(&(index, _, _)) = bitmaps
            .iter()
            .filter(|b| b.1 > time)
            .max_by(|a, b| a.1.total_cmp(&b.1))
        {
            cues.remove(index);
        } else {
            // An oversized active display set clears; it must not pin unbounded CPU memory.
            for cue in cues.iter_mut() {
                if let Some(b) = &mut cue.bitmap {
                    b.images = std::sync::Arc::new(vec![]);
                }
            }
            break;
        }
    }
}
#[cfg(test)]
mod bitmap_budget_tests {
    use super::*;
    use crate::rich_subtitle::{Format, Image};
    use std::sync::Arc;
    #[test]
    fn expired_bitmaps_do_not_accumulate_for_two_minutes() {
        let bytes: Arc<Vec<u8>> = Arc::new(vec![255; 4 * 1024 * 1024]);
        let image = Image {
            x: 0,
            y: 0,
            width: 1024,
            height: 1024,
            stride: 4096,
            display: [1024, 1024],
            bytes,
            color: 0,
            format: Format::Rgba,
        };
        let mut cues = vec![];
        for index in 0..40 {
            let start = index as f64 / 30.0;
            push_cue(
                &mut cues,
                Cue {
                    start,
                    end: f64::INFINITY,
                    text: String::new(),
                    styled_text: None,
                    ass: None,
                    webvtt: None,
                    bitmap: Some(Bitmap {
                        canvas: [1920, 1080],
                        images: Arc::new(vec![image.clone()]),
                    }),
                },
                start,
            );
        }
        assert_eq!(
            cues.len(),
            1,
            "expired RGBA images are not subtitle history"
        );
    }
    #[test]
    fn future_bitmap_read_ahead_has_an_aggregate_byte_budget() {
        let image = Image {
            x: 0,
            y: 0,
            width: 1024,
            height: 1024,
            stride: 4096,
            display: [1024, 1024],
            bytes: Arc::new(vec![255; 4 * 1024 * 1024]),
            color: 0,
            format: Format::Rgba,
        };
        let mut cues = vec![];
        for index in 0..40 {
            push_cue(
                &mut cues,
                Cue {
                    start: index as f64 / 30.0,
                    end: f64::INFINITY,
                    text: String::new(),
                    styled_text: None,
                    ass: None,
                    webvtt: None,
                    bitmap: Some(Bitmap {
                        canvas: [1920, 1080],
                        images: Arc::new(vec![image.clone()]),
                    }),
                },
                0.0,
            );
        }
        let retained: usize = cues
            .iter()
            .filter_map(|c| c.bitmap.as_ref())
            .flat_map(|b| b.images.iter())
            .map(|i| i.bytes.len())
            .sum();
        assert!(
            retained <= 64 * 1024 * 1024,
            "future bitmaps bypassed the aggregate budget: {retained}"
        );
        assert!(
            cues.iter().any(|c| c.start == 0.0),
            "the active display set must be retained"
        );
    }
}
