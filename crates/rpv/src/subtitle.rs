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
            "ass" | "ssa" | "srt" | "vtt" | "idx" | "sup"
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
        Some("sup") => 5,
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
    // 1. Exact stem matches beside the video (.ass/.ssa/.srt/.vtt/.idx/.sup).
    for ext in ["ass", "ssa", "srt", "vtt", "idx", "sup"] {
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

/// Loads an external subtitle file (`.ass`, `.ssa`, `.srt`, `.vtt`, `.idx` + sibling `.sub`, or `.sup`).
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
        "sup" => {
            let bytes = std::fs::read(path)?;
            let (sets, canvas) = rpv_pgs::decode_sup(&bytes);
            let mut cues = Vec::new();
            for i in 0..sets.len() {
                if sets[i].rects.is_empty() {
                    continue;
                }
                let start = sets[i].pts as f64 / 90_000.0;
                let end = sets
                    .get(i + 1)
                    .map(|next| next.pts as f64 / 90_000.0)
                    .filter(|&e| e > start)
                    .unwrap_or(start + 5.0);
                let images: Vec<crate::rich_subtitle::Image> = sets[i]
                    .rects
                    .iter()
                    .filter(|r| r.width > 0 && r.height > 0)
                    .map(|r| crate::rich_subtitle::Image {
                        x: r.x as i32,
                        y: r.y as i32,
                        width: r.width,
                        height: r.height,
                        stride: r.width.saturating_mul(4),
                        display: [r.width, r.height],
                        bytes: std::sync::Arc::new(r.rgba.clone()),
                        color: 0,
                        format: crate::rich_subtitle::Format::Rgba,
                    })
                    .collect();
                if images.is_empty() {
                    continue;
                }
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
                codec: rpv_core::Codec::Pgs,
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

/// Returns the start time of the previous (`dir < 0`) or next (`dir > 0`) cue relative to
/// `current_s`, preferring non-sign dialogue cues, deduplicating nearly simultaneous starts
/// (`< 0.08 s`), and applying a `0.15 s` backward guard so repeated presses always step back.
pub fn adjacent_cue_start(cues: &[Cue], current_s: f64, dir: i8) -> Option<f64> {
    if cues.is_empty() || dir == 0 {
        return None;
    }
    let collect = |only_dialogue: bool| -> Vec<f64> {
        let mut starts: Vec<f64> = cues
            .iter()
            .filter(|c| c.start.is_finite() && c.end > c.start)
            .filter(|c| {
                !only_dialogue
                    || c.ass
                        .as_ref()
                        .is_none_or(|a| !crate::sub_style::is_sign(&a.event))
            })
            .map(|c| c.start)
            .collect();
        starts.sort_by(f64::total_cmp);
        starts.dedup_by(|a, b| (*a - *b).abs() < 0.08);
        starts
    };
    let mut starts = collect(true);
    if starts.is_empty() {
        starts = collect(false);
    }
    if dir > 0 {
        starts.into_iter().find(|&t| t > current_s + 0.05)
    } else {
        starts.into_iter().rev().find(|&t| t < current_s - 0.15)
    }
}

fn is_all_caps_label(prefix: &str) -> bool {
    let trimmed = prefix.trim().trim_start_matches('-').trim();
    if trimmed.is_empty() || trimmed.len() > 28 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http") || lower.starts_with("www") {
        return false;
    }
    let mut letters = 0usize;
    for ch in trimmed.chars() {
        if ch.is_alphabetic() {
            if !ch.is_uppercase() {
                return false;
            }
            letters += 1;
        } else if !matches!(ch, ' ' | '.' | '\'' | '-' | '0'..='9' | '/') {
            return false;
        }
    }
    letters >= 2
}

fn is_sdh_paren(content: &str, whole_line: bool, at_edge: bool) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains('♪') || trimmed.contains('♫') {
        return true;
    }
    if whole_line {
        return true;
    }
    let letters: Vec<char> = trimmed.chars().filter(|c| c.is_alphabetic()).collect();
    if !letters.is_empty() && letters.iter().all(|c| c.is_uppercase()) && letters.len() >= 2 {
        return true;
    }
    if at_edge {
        let lower = trimmed.to_lowercase();
        const CUE_WORDS: &[&str] = &[
            "music",
            "música",
            "musica",
            "sigh",
            "suspir",
            "laugh",
            "ris",
            "cough",
            "toss",
            "gasp",
            "sob",
            "cry",
            "chor",
            "groan",
            "gem",
            "pant",
            "ofeg",
            "whisper",
            "sussur",
            "scream",
            "grit",
            "applause",
            "aplaus",
            "door",
            "porta",
            "phone",
            "telefon",
            "bell",
            "sino",
            "knock",
            "batid",
            "thunder",
            "trov",
            "rain",
            "chuv",
            "footstep",
            "passos",
            "snicker",
            "chuckle",
            "snort",
            "yawn",
            "bocej",
            "exhale",
            "inhale",
            "cheering",
            "crowd",
            "multid",
            "gunshot",
            "tiro",
            "explosion",
            "explos",
            "engine",
            "motor",
            "siren",
            "sirene",
            "alarm",
            "alarme",
            "beep",
            "static",
            "ruído",
            "ruido",
            "silence",
            "silêncio",
            "silencio",
            "speaking",
            "falando",
        ];
        if CUE_WORDS.iter().any(|w| lower.contains(w)) {
            return true;
        }
    }
    false
}

fn is_edge_punctuation(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '!' | '?' | ',' | ';' | ':' | '…' | '"' | '\'' | '”' | '’'
            )
    })
}

/// Returns byte ranges of paired `♪...♪` / `♫...♫` music spans to drop, or `None` when an
/// unpaired note indicates a pure sung-lyric line that should be dropped whole.
fn music_drop_ranges(s: &str) -> Option<Vec<(usize, usize)>> {
    let mut ranges = Vec::new();
    let mut open: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        if ch == '♪' || ch == '♫' {
            if let Some(start) = open.take() {
                ranges.push((start, idx + ch.len_utf8()));
            } else {
                open = Some(idx);
            }
        }
    }
    if open.is_some() { None } else { Some(ranges) }
}

fn in_ranges(ranges: &[(usize, usize)], pos: usize) -> bool {
    ranges.iter().any(|&(s, e)| pos >= s && pos < e)
}

/// Strips CC/SDH markers from a single plain text line while preserving timestamps (`10:30`),
/// URLs, and normal mid-sentence parentheses.
fn strip_sdh_line(raw: &str) -> String {
    let trimmed_full = raw.trim();
    if trimmed_full.is_empty() {
        return String::new();
    }
    let Some(music_ranges) = music_drop_ranges(raw) else {
        return String::new();
    };
    // Remove [...] blocks and paired ♪...♪ / ♫...♫ music spans unconditionally.
    let mut no_brackets = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for (idx, ch) in raw.char_indices() {
        if in_ranges(&music_ranges, idx) {
            continue;
        }
        match ch {
            '[' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            _ if depth == 0 => no_brackets.push(ch),
            _ => {}
        }
    }
    // Strip leading ALL-CAPS speaker label like `JOHN:` or `- MARCO:` before evaluating
    // edge `(...)` cues so leading `(sighs)` after a speaker label is detected at the start.
    let mut result = no_brackets.trim().to_owned();
    let had_dash = result.starts_with("- ") || result.starts_with("— ");
    let body = if had_dash {
        result.chars().skip(2).collect::<String>()
    } else {
        result.clone()
    };
    if let Some((prefix, rest)) = body.split_once(':') {
        let rest_first = rest.chars().next();
        let is_time = prefix.chars().all(|c| c.is_ascii_digit())
            && rest_first.is_some_and(|c| c.is_ascii_digit());
        if !is_time && is_all_caps_label(prefix) {
            let cleaned = rest.trim();
            result = if cleaned.is_empty() {
                String::new()
            } else if had_dash {
                format!("- {cleaned}")
            } else {
                cleaned.to_owned()
            };
        }
    }
    // Remove conservative (...) blocks at line start or end in a bounded fixpoint loop so
    // chained edge cues like `(coughing) (sighs)` are both stripped cleanly.
    loop {
        let trimmed_body = result
            .trim()
            .strip_prefix("- ")
            .or_else(|| result.trim().strip_prefix("— "))
            .unwrap_or_else(|| result.trim());
        let whole_paren = trimmed_body.starts_with('(')
            && trimmed_body.ends_with(')')
            && trimmed_body.chars().filter(|&c| c == '(').count() == 1
            && trimmed_body.chars().filter(|&c| c == ')').count() == 1;
        let mut out = String::with_capacity(result.len());
        let mut idx = 0usize;
        let mut removed = false;
        let bytes = result.as_bytes();
        while idx < bytes.len() {
            if bytes[idx] == b'('
                && let Some(rel_end) = result[idx + 1..].find(')')
            {
                let inner = &result[idx + 1..idx + 1 + rel_end];
                let before = out.trim();
                let after = &result[idx + 1 + rel_end + 1..];
                let at_start = before.is_empty() || before == "-" || before == "—";
                let at_end = is_edge_punctuation(after);
                if is_sdh_paren(inner, whole_paren, at_start || at_end) {
                    idx += rel_end + 2;
                    removed = true;
                    continue;
                }
            }
            let ch = result[idx..].chars().next().unwrap();
            out.push(ch);
            idx += ch.len_utf8();
        }
        result = out.trim().to_owned();
        if !removed || result.is_empty() {
            break;
        }
    }
    // Collapse repeated spaces left behind by removals.
    let mut collapsed = String::with_capacity(result.len());
    let mut prev_space = false;
    for ch in result.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    collapsed.trim().to_owned()
}

/// Strips CC/SDH markers from plain multi-line subtitle text.
pub fn strip_sdh_text(text: &str) -> String {
    let kept: Vec<String> = text
        .lines()
        .map(strip_sdh_line)
        .filter(|l| !l.is_empty() && l != "-" && l != "—")
        .collect();
    kept.join("\n")
}

/// Strips CC/SDH markers outside ASS `{...}` override blocks while keeping tags intact.
/// Skips lines containing vector drawings, karaoke tags, or sign placement (`\pos`/`\move`).
pub fn strip_sdh_ass_text(text: &str) -> String {
    if text.contains("\\pos(")
        || text.contains("\\move(")
        || text.contains("\\p1")
        || text.contains("\\p2")
        || text.contains("\\p3")
        || text.contains("\\p4")
        || text.contains("\\k")
        || text.contains("\\K")
    {
        return text.to_owned();
    }
    // Split on `\N`/`\n` outside `{...}` tags.
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_brace = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                in_brace = true;
                current.push(ch);
            }
            '}' => {
                in_brace = false;
                current.push(ch);
            }
            '\\' if !in_brace && matches!(chars.peek(), Some('N' | 'n')) => {
                chars.next();
                lines.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    lines.push(current);

    let mut out_lines = Vec::new();
    for line in lines {
        // Split into alternating tag ({...}) and visible text segments.
        let mut segments: Vec<(bool, String)> = Vec::new();
        let mut cur = String::new();
        let mut brace = false;
        for ch in line.chars() {
            if ch == '{' {
                if !cur.is_empty() {
                    segments.push((brace, std::mem::take(&mut cur)));
                }
                brace = true;
                cur.push(ch);
            } else if ch == '}' {
                cur.push(ch);
                segments.push((true, std::mem::take(&mut cur)));
                brace = false;
            } else {
                cur.push(ch);
            }
        }
        if !cur.is_empty() {
            segments.push((brace, cur));
        }

        let mut visible = String::new();
        for (is_tag, seg) in &segments {
            if !*is_tag {
                visible.push_str(seg);
            }
        }
        let visible_trimmed = visible.trim();
        let Some(music_ranges) = (if visible_trimmed.is_empty() {
            None
        } else {
            music_drop_ranges(&visible)
        }) else {
            continue;
        };
        // Check whole-line (...) removal across tags.
        let whole_paren = visible_trimmed.starts_with('(')
            && visible_trimmed.ends_with(')')
            && visible_trimmed.chars().filter(|&c| c == '(').count() == 1
            && visible_trimmed.chars().filter(|&c| c == ')').count() == 1;
        if whole_paren {
            continue;
        }

        // First find [...], paired ♪...♪ / ♫...♫, and leading ALL-CAPS speaker label ranges on
        // visible text, then strip conservative edge (...) spans in a bounded fixpoint loop while
        // keeping every {...} block in its exact original position.
        let mut cleaned_segs: Vec<(bool, String)> = Vec::with_capacity(segments.len());
        let mut bracket_depth = 0usize;
        let mut bracket_ranges: Vec<(usize, usize)> = Vec::new();
        {
            let mut idx = 0usize;
            let mut bstart: Option<usize> = None;
            let mut bdepth = 0usize;
            let vbytes = visible.as_bytes();
            while idx < vbytes.len() {
                let ch = visible[idx..].chars().next().unwrap();
                if in_ranges(&music_ranges, idx) {
                    idx += ch.len_utf8();
                    continue;
                }
                if ch == '[' {
                    if bdepth == 0 {
                        bstart = Some(idx);
                    }
                    bdepth += 1;
                    idx += ch.len_utf8();
                    continue;
                }
                if ch == ']' && bdepth > 0 {
                    bdepth -= 1;
                    let end = idx + ch.len_utf8();
                    if bdepth == 0
                        && let Some(start) = bstart.take()
                    {
                        bracket_ranges.push((start, end));
                    }
                    idx = end;
                    continue;
                }
                idx += ch.len_utf8();
            }
            if let Some(start) = bstart {
                bracket_ranges.push((start, visible.len()));
            }
        }
        // Compute optional leading ALL-CAPS speaker label removal range starting from the first
        // byte in `visible` that is neither whitespace nor already inside a dropped music/bracket span.
        let speaker_drop: Option<(usize, usize, usize)> = {
            let mut first_active = visible.len();
            for (i, ch) in visible.char_indices() {
                if in_ranges(&music_ranges, i)
                    || in_ranges(&bracket_ranges, i)
                    || ch.is_whitespace()
                {
                    continue;
                }
                first_active = i;
                break;
            }
            let after_ws = &visible[first_active..];
            let dash_len = if after_ws.starts_with("- ") {
                2
            } else if after_ws.starts_with("— ") {
                "— ".len()
            } else {
                0
            };
            let body_start = first_active + dash_len;
            let body = &visible[body_start..];
            body.split_once(':').and_then(|(prefix, rest)| {
                let rest_first = rest.chars().next();
                let is_time = prefix.chars().all(|c| c.is_ascii_digit())
                    && rest_first.is_some_and(|c| c.is_ascii_digit());
                if !is_time && is_all_caps_label(prefix) {
                    let colon_end = body_start + prefix.len() + 1;
                    let mut end = colon_end;
                    for ch in visible[colon_end..].chars() {
                        if ch.is_whitespace() {
                            end += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    Some((first_active, dash_len, end))
                } else {
                    None
                }
            })
        };
        let is_speaker_dropped = |pos: usize| -> bool {
            speaker_drop.is_some_and(|(lead, dash_len, sp_end)| {
                pos >= lead && pos < sp_end && !(dash_len > 0 && pos < lead + dash_len)
            })
        };
        let mut sdh_paren_ranges: Vec<(usize, usize)> = Vec::new();
        loop {
            let mut added = false;
            let mut idx = 0usize;
            while idx < visible.len() {
                let ch = visible[idx..].chars().next().unwrap();
                if in_ranges(&music_ranges, idx)
                    || in_ranges(&bracket_ranges, idx)
                    || in_ranges(&sdh_paren_ranges, idx)
                    || is_speaker_dropped(idx)
                {
                    idx += ch.len_utf8();
                    continue;
                }
                if ch == '('
                    && let Some(rel_end) = visible[idx + 1..].find(')')
                {
                    let end = idx + 1 + rel_end + 1;
                    let inner = &visible[idx + 1..idx + 1 + rel_end];
                    let before_rem: String = visible[..idx]
                        .char_indices()
                        .filter(|&(i, _)| {
                            !in_ranges(&music_ranges, i)
                                && !in_ranges(&bracket_ranges, i)
                                && !in_ranges(&sdh_paren_ranges, i)
                                && !is_speaker_dropped(i)
                        })
                        .map(|(_, c)| c)
                        .collect();
                    let after_rem: String = visible[end..]
                        .char_indices()
                        .filter(|&(i, _)| {
                            let pos = end + i;
                            !in_ranges(&music_ranges, pos)
                                && !in_ranges(&bracket_ranges, pos)
                                && !in_ranges(&sdh_paren_ranges, pos)
                                && !is_speaker_dropped(pos)
                        })
                        .map(|(_, c)| c)
                        .collect();
                    let bt = before_rem.trim();
                    let at_start = bt.is_empty() || bt == "-" || bt == "—";
                    let at_end = is_edge_punctuation(&after_rem);
                    let whole_line = at_start && after_rem.trim().is_empty();
                    if is_sdh_paren(inner, whole_line, at_start || at_end) {
                        sdh_paren_ranges.push((idx, end));
                        added = true;
                        idx = end;
                        continue;
                    }
                }
                idx += ch.len_utf8();
            }
            if !added {
                break;
            }
        }

        let mut vis_offset = 0usize;
        let mut prev_space = false;
        let mut emitted_visible = false;
        for (is_tag, seg) in segments {
            if is_tag {
                cleaned_segs.push((true, seg));
                continue;
            }
            let mut out = String::with_capacity(seg.len());
            for ch in seg.chars() {
                let byte_pos = vis_offset;
                let ch_len = ch.len_utf8();
                vis_offset += ch_len;
                if in_ranges(&music_ranges, byte_pos) {
                    continue;
                }
                if ch == '[' {
                    bracket_depth += 1;
                    continue;
                }
                if ch == ']' && bracket_depth > 0 {
                    bracket_depth -= 1;
                    continue;
                }
                if bracket_depth > 0 {
                    continue;
                }
                if in_ranges(&sdh_paren_ranges, byte_pos) {
                    continue;
                }
                if let Some((lead, dash_len, sp_end)) = speaker_drop
                    && byte_pos >= lead
                    && byte_pos < sp_end
                {
                    let in_prefix_dash = dash_len > 0 && byte_pos < lead + dash_len;
                    if !in_prefix_dash {
                        continue;
                    }
                }
                if ch.is_whitespace() {
                    if emitted_visible && !prev_space {
                        out.push(' ');
                        prev_space = true;
                    }
                } else {
                    out.push(ch);
                    emitted_visible = true;
                    prev_space = false;
                }
            }
            if !out.is_empty() {
                cleaned_segs.push((false, out));
            }
        }

        // Trim trailing whitespace from the last non-tag segment.
        for (is_tag, seg) in cleaned_segs.iter_mut().rev() {
            if !*is_tag {
                let trimmed_len = seg.trim_end().len();
                seg.truncate(trimmed_len);
                if !seg.is_empty() {
                    break;
                }
            }
        }

        let remaining_vis: String = cleaned_segs
            .iter()
            .filter(|(is_tag, _)| !*is_tag)
            .map(|(_, s)| s.as_str())
            .collect();
        let remaining_trimmed = remaining_vis.trim();
        if remaining_trimmed.is_empty() || remaining_trimmed == "-" || remaining_trimmed == "—" {
            continue;
        }
        let rebuilt: String = cleaned_segs.into_iter().map(|(_, s)| s).collect();
        out_lines.push(rebuilt);
    }
    out_lines.join("\\N")
}

/// Applies CC/SDH stripping to a slice of cues, dropping cues that become empty while leaving
/// bitmap cues and sign/karaoke/lyrics ASS events untouched.
pub fn strip_sdh_cues(cues: &[Cue]) -> Vec<Cue> {
    let mut out = Vec::with_capacity(cues.len());
    for cue in cues {
        if cue.bitmap.is_some() {
            out.push(cue.clone());
            continue;
        }
        if let Some(ass) = &cue.ass {
            if crate::sub_style::is_sign(&ass.event)
                || crate::sub_style::is_excluded_style_name(&ass.event.style)
            {
                out.push(cue.clone());
                continue;
            }
            let cleaned_ass = strip_sdh_ass_text(&ass.event.text);
            let cleaned_plain = strip_sdh_text(&cue.text);
            if cleaned_ass.trim().is_empty() && cleaned_plain.is_empty() {
                continue;
            }
            if cleaned_ass == ass.event.text && cleaned_plain == cue.text {
                out.push(cue.clone());
                continue;
            }
            let mut next = cue.clone();
            next.text = cleaned_plain;
            next.styled_text = cue
                .styled_text
                .as_deref()
                .map(strip_sdh_ass_text)
                .filter(|s| !s.is_empty());
            if let Some(rich) = next.ass.as_mut() {
                let event = &mut std::sync::Arc::make_mut(rich).event;
                if cleaned_ass != event.text {
                    event.text = cleaned_ass.clone();
                    event.spans = rpv_ass::parse_text(&cleaned_ass);
                }
            }
            out.push(next);
            continue;
        }
        let cleaned_plain = strip_sdh_text(&cue.text);
        if cleaned_plain.is_empty() {
            continue;
        }
        if cleaned_plain == cue.text {
            out.push(cue.clone());
            continue;
        }
        let mut next = cue.clone();
        next.text = cleaned_plain;
        next.styled_text = cue
            .styled_text
            .as_deref()
            .map(strip_sdh_ass_text)
            .filter(|s| !s.is_empty());
        out.push(next);
    }
    out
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

    #[test]
    fn sup_sidecar_is_discovered_and_decoded_into_pgs_bitmap_cues() {
        fn sup_rec(pts: u32, kind: u8, body: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(13 + body.len());
            out.extend_from_slice(b"PG");
            out.extend_from_slice(&pts.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.push(kind);
            out.extend_from_slice(&(body.len() as u16).to_be_bytes());
            out.extend_from_slice(body);
            out
        }
        let dir = std::env::temp_dir().join(format!("rpv-sup-sidecar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("movie.mkv");
        let sup = dir.join("movie.sup");
        std::fs::write(&video, b"").unwrap();
        let mut bytes = Vec::new();
        // PCS: 1920x1080, fps=0x10, id=1, state=0x80, update=0, pal=0, count=1, obj=1 at (10,20).
        let mut pcs = vec![
            0x07, 0x80, 0x04, 0x38, 0x10, 0x00, 0x01, 0x80, 0x00, 0x00, 0x01,
        ];
        pcs.extend_from_slice(&[0x00, 0x01, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x14]);
        bytes.extend(sup_rec(90_000, 0x16, &pcs));
        // PDS: palette 0, version 0, entry 1 = white opaque (Y=235, Cr=128, Cb=128, A=255).
        bytes.extend(sup_rec(
            90_000,
            0x14,
            &[0x00, 0x00, 0x01, 235, 128, 128, 255],
        ));
        // ODS: object 1, version 0, first+last (0xc0), len=4+3=7, 2x1 bitmap.
        bytes.extend(sup_rec(
            90_000,
            0x15,
            &[
                0x00, 0x01, 0x00, 0xc0, 0x00, 0x00, 0x07, 0x00, 0x02, 0x00, 0x01, 1, 1, 0,
            ],
        ));
        bytes.extend(sup_rec(90_000, 0x80, &[]));
        // Clear display set at 3.0s (270_000 ticks).
        bytes.extend(sup_rec(
            270_000,
            0x16,
            &[
                0x07, 0x80, 0x04, 0x38, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00,
            ],
        ));
        bytes.extend(sup_rec(270_000, 0x80, &[]));
        std::fs::write(&sup, &bytes).unwrap();

        assert!(is_subtitle_path(&sup));
        let (track, paths) = discover_ordered(&video, &[]);
        assert_eq!(paths, vec![sup.clone()]);
        let track = track.expect("discovered .sup sidecar");
        assert_eq!(track.codec, rpv_core::Codec::Pgs);
        assert_eq!(track.cues.len(), 1);
        let cue = &track.cues[0];
        assert!((cue.start - 1.0).abs() < 1e-6);
        assert!((cue.end - 3.0).abs() < 1e-6);
        let bm = cue.bitmap.as_ref().expect("bitmap cue");
        assert_eq!(bm.canvas, [1920, 1080]);
        assert_eq!(bm.images.len(), 1);
        assert_eq!((bm.images[0].x, bm.images[0].y), (10, 20));
        assert_eq!((bm.images[0].width, bm.images[0].height), (2, 1));
        assert_eq!(bm.images[0].format, Format::Rgba);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adjacent_cue_start_prefers_dialogue_dedups_and_guards_back_seek() {
        let cues = vec![
            Cue {
                start: 1.0,
                end: 2.0,
                text: "First".into(),
                styled_text: None,
                ass: None,
                webvtt: None,
                bitmap: None,
            },
            Cue {
                start: 1.04,
                end: 2.0,
                text: "Layer2".into(),
                styled_text: None,
                ass: None,
                webvtt: None,
                bitmap: None,
            },
            Cue {
                start: 5.0,
                end: 7.0,
                text: "Second".into(),
                styled_text: None,
                ass: None,
                webvtt: None,
                bitmap: None,
            },
        ];
        assert_eq!(adjacent_cue_start(&cues, 0.0, 1), Some(1.0));
        assert_eq!(adjacent_cue_start(&cues, 1.0, 1), Some(5.0));
        assert_eq!(adjacent_cue_start(&cues, 5.05, -1), Some(1.0));
        assert_eq!(adjacent_cue_start(&cues, 1.05, -1), None);
    }

    #[test]
    fn strip_sdh_cleans_markers_and_preserves_inline_ass_tags() {
        assert_eq!(
            strip_sdh_text("[laughs]\n♪ music ♪\nJOHN: Meet at 10:30 (really) https://example.com"),
            "Meet at 10:30 (really) https://example.com"
        );
        assert_eq!(
            strip_sdh_text("[laughs] ♪ music ♪ JOHN: Meet at 10:30"),
            "Meet at 10:30"
        );
        assert_eq!(strip_sdh_text("♪ Never gonna give you up"), "");
        assert_eq!(
            strip_sdh_ass_text(r"{\i1}Hello{\i0} [laughs]"),
            r"{\i1}Hello{\i0}"
        );
        assert_eq!(
            strip_sdh_ass_text(r"{\an8\pos(10,20)}[Sign]"),
            r"{\an8\pos(10,20)}[Sign]"
        );
        assert_eq!(
            strip_sdh_ass_text(r"{\i1}(sighs){\i0} Fine"),
            r"{\i1}{\i0}Fine"
        );
        assert_eq!(
            strip_sdh_ass_text(r"JOHN: {\i1}Wait{\i0}"),
            r"{\i1}Wait{\i0}"
        );
        assert_eq!(
            strip_sdh_ass_text(r"[laughs] ♪ music ♪ JOHN: Meet at 10:30\N{\i1}Hello{\i0} [sighs]"),
            r"Meet at 10:30\N{\i1}Hello{\i0}"
        );
        assert_eq!(
            strip_sdh_ass_text(r"{\i1}♪ soft jazz ♪{\i0} Hello"),
            r"{\i1}{\i0}Hello"
        );
        assert_eq!(strip_sdh_ass_text(r"{\k50}La [music]"), r"{\k50}La [music]");
        // Bug 8: trailing and speaker-adjacent SDH cues in plain text and ASS.
        assert_eq!(
            strip_sdh_text("[dramatic music] JOHN: Hello world (sighs)"),
            "Hello world"
        );
        assert_eq!(
            strip_sdh_text("[dramatic music] JOHN: ♪ Hello world ♪ (sighs)"),
            ""
        );
        assert_eq!(strip_sdh_text("JOHN: (sighs) Let's go"), "Let's go");
        assert_eq!(strip_sdh_text("- MARCO: Wait (coughing) (sighs)"), "- Wait");
        assert_eq!(
            strip_sdh_ass_text(r"{\i1}[music] JOHN: Hello world (sighs){\i0}"),
            r"{\i1}Hello world{\i0}"
        );
        assert_eq!(strip_sdh_text("He (probably) left"), "He (probably) left");
        assert_eq!(strip_sdh_text("Meet me at 10:30"), "Meet me at 10:30");
        assert_eq!(strip_sdh_text("Hello (to John)"), "Hello (to John)");
    }
}
