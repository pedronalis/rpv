//! `.idx` index parsing and the `.idx` + `.sub` decode driver.
//!
//! The parser follows FFmpeg's `vobsub` demuxer: the header lines before the
//! first `id:` become the decoder extradata (that is what Matroska stores as
//! CodecPrivate), `delay:` shifts the timestamps that come after it, and the
//! timestamps are ordered by file position, with the PTS breaking ties.

use crate::{Decoder, DisplaySet, SubFile};
use rpv_core::{Error, Result};

/// The index of one `.idx` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Idx {
    /// `size:` line: the video rectangle the subtitles were authored for.
    pub size: Option<(u32, u32)>,
    /// `palette:` line: sixteen RGB values, the last value parsed wins.
    pub palette: Option<[u32; 16]>,
    /// `custom colors:` line. Parsed and exposed for callers that want the
    /// user's overrides; FFmpeg's dvdsub decoder ignores it, so decoding here
    /// keeps using `palette:` to stay bit-exact with the oracle.
    pub custom_colors: Option<CustomColors>,
    /// `delay:` line in milliseconds, applied to the timestamps after it.
    pub delay_ms: i64,
    /// `langidx:` line, the position of the default stream in `creation_order`.
    pub langidx: Option<usize>,
    /// Subtitle tracks, in the order their `id:` lines appear.
    pub streams: Vec<IdxStream>,
    /// Positions in `streams` of the tracks that received a timestamp, in the
    /// order FFmpeg creates its streams (first timestamp first). `langidx` and
    /// the FFmpeg stream indexes refer to this list, not to `streams`.
    pub creation_order: Vec<usize>,
    /// Header text kept as the decoder extradata, the lines before the first
    /// `id:` (what Matroska stores as CodecPrivate).
    pub header: String,
}

/// The optional `custom colors:` overrides of an `.idx` header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CustomColors {
    /// `custom colors: ON` (the four values below replace the palette nibbles).
    pub enabled: bool,
    /// Four transparency flags from `tridx:`, most significant nibble first.
    pub transparent: [bool; 4],
    /// Four RGB values from `colors:`.
    pub colors: [u32; 4],
}

/// One subtitle track of an `.idx` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdxStream {
    /// Language code from the `id:` line (`en`, `pt-BR`, `und`...).
    pub language: String,
    /// Stream index from the `id:` line, used as the MPEG-PS substream number.
    pub index: u32,
    /// `alt:` title, when the file has one.
    pub title: Option<String>,
    /// Timestamps in file-position order.
    pub entries: Vec<IdxEntry>,
}

/// One `timestamp:` line: a PTS and the `.sub` offset of its SPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdxEntry {
    /// PTS in milliseconds after applying `delay:`.
    pub pts_ms: i64,
    /// Byte offset of the MPEG-PS pack that holds the SPU.
    pub filepos: u64,
}

impl Idx {
    /// Parses the text of an `.idx` file (or the Matroska CodecPrivate).
    ///
    /// Timestamps are accepted in the usual `HH:MM:SS:mmm` form and `filepos`
    /// in hexadecimal. A malformed timestamp is an error; unrelated lines are
    /// ignored, as FFmpeg ignores them.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let text = String::from_utf8_lossy(data);
        let mut idx = Self::default();
        let mut header_parsed = false;
        let mut current: Option<usize> = None;
        let mut delay = 0i64;

        for raw in text.lines() {
            let line = raw.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("id:") {
                let (language, index) = parse_id(rest);
                idx.streams.push(IdxStream {
                    language,
                    index,
                    title: None,
                    entries: Vec::new(),
                });
                current = Some(idx.streams.len() - 1);
                header_parsed = true;
            } else if let Some(rest) = line.strip_prefix("alt:") {
                if let Some(stream) = current.and_then(|at| idx.streams.get_mut(at)) {
                    stream.title = Some(rest.trim().to_string());
                }
                header_parsed = true;
            } else if let Some(rest) = line.strip_prefix("timestamp:") {
                let Some(at) = current else {
                    return Err(Error::Invalid("timestamp before any id line".into()));
                };
                let entry = parse_timestamp(rest, delay)?;
                if idx.streams[at].entries.is_empty() {
                    idx.creation_order.push(at);
                }
                idx.streams[at].entries.push(entry);
            } else if let Some(rest) = line.strip_prefix("delay:") {
                delay = parse_delay(rest);
            } else if let Some(rest) = line.strip_prefix("langidx:") {
                idx.langidx = rest.trim().parse().ok();
            } else if !header_parsed {
                if let Some(rest) = line.strip_prefix("size:") {
                    if let Some(size) = parse_size(rest) {
                        idx.size = Some(size);
                    }
                } else if let Some(rest) = line.strip_prefix("palette:") {
                    idx.palette = Some(parse_palette(rest));
                } else if let Some(rest) = line.strip_prefix("custom colors:") {
                    idx.custom_colors = Some(parse_custom_colors(rest));
                }
                // FFmpeg copies every non-comment header line verbatim.
                if !line.starts_with('#') {
                    idx.header.push_str(line);
                    idx.header.push('\n');
                }
            }
        }

        idx.delay_ms = delay;
        for stream in &mut idx.streams {
            stream
                .entries
                .sort_by_key(|entry| (entry.filepos, entry.pts_ms));
        }
        Ok(idx)
    }

    /// The stream FFmpeg would mark default with `langidx:`.
    #[must_use]
    pub fn default_stream(&self) -> Option<&IdxStream> {
        self.langidx.and_then(|at| self.created_stream(at))
    }

    /// The stream FFmpeg creates at `av_index` (the position of the track's
    /// first timestamp in the index file).
    #[must_use]
    pub fn created_stream(&self, av_index: usize) -> Option<&IdxStream> {
        self.creation_order
            .get(av_index)
            .and_then(|&at| self.streams.get(at))
    }

    /// Iterates the streams FFmpeg would create, in its stream-index order.
    pub fn created_streams(&self) -> impl Iterator<Item = &IdxStream> {
        self.creation_order
            .iter()
            .filter_map(|&at| self.streams.get(at))
    }

    /// Finds a stream by its `index:` value.
    #[must_use]
    pub fn stream(&self, index: u32) -> Option<&IdxStream> {
        self.streams.iter().find(|stream| stream.index == index)
    }

    /// Decodes every visible subtitle of one stream, reading the `.sub` bytes.
    ///
    /// Invisible SPUs (empty command lists, fully transparent bitmaps) are
    /// dropped, matching the frames FFmpeg reports as decoded.
    #[must_use]
    pub fn decode(&self, sub: &[u8], stream: u32) -> Vec<DisplaySet> {
        decode_idx_sub(self, sub, stream)
    }
}

/// Decodes every visible subtitle of `stream` from an `.idx` and its `.sub`.
#[must_use]
pub fn decode_idx_sub(idx: &Idx, sub: &[u8], stream: u32) -> Vec<DisplaySet> {
    let Some(track) = idx.stream(stream) else {
        return Vec::new();
    };
    let reader = SubFile::new(sub);
    let mut decoder = Decoder::from_idx(idx);
    let mut sets = Vec::new();
    for (at, entry) in track.entries.iter().enumerate() {
        let end = track
            .entries
            .get(at + 1)
            .map_or(sub.len() as u64, |next| next.filepos);
        let spu = reader.extract(track.index, entry.filepos, end);
        if let Some(set) = decoder.decode(&spu, entry.pts_ms) {
            sets.push(set);
        }
    }
    sets
}

fn parse_id(rest: &str) -> (String, u32) {
    let (language, index) = match rest.split_once("index:") {
        Some((language, index)) => (language, Some(index)),
        None => (rest, None),
    };
    let language = language.trim().trim_end_matches(',').trim();
    let index = index
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    let language = if language.is_empty() {
        "und".to_string()
    } else {
        language.to_string()
    };
    (language, index)
}

fn parse_timestamp(rest: &str, delay: i64) -> Result<IdxEntry> {
    let (time, pos) = rest
        .split_once("filepos:")
        .ok_or_else(|| Error::Invalid("timestamp without filepos".into()))?;
    let pts = parse_time(time.trim().trim_end_matches(',').trim())
        .ok_or_else(|| Error::Invalid("malformed timestamp".into()))?;
    let filepos = u64::from_str_radix(pos.trim(), 16)
        .map_err(|_| Error::Invalid("malformed filepos".into()))?;
    Ok(IdxEntry {
        pts_ms: pts.saturating_add(delay),
        filepos,
    })
}

/// Parses `HH:MM:SS:mmm` into milliseconds. A negative `delay:` can move the
/// PTS before zero, and FFmpeg keeps it, so no clamping happens here.
fn parse_time(text: &str) -> Option<i64> {
    let mut fields = text.split(':');
    let hours: i64 = fields.next()?.trim().parse().ok()?;
    let minutes: i64 = fields.next()?.trim().parse().ok()?;
    let seconds: i64 = fields.next()?.trim().parse().ok()?;
    let fraction = fields.next()?.trim();
    if fields.next().is_some() {
        return None;
    }
    let digits: i64 = fraction.parse().ok()?;
    let scale = match fraction.len() {
        1 => 100,
        2 => 10,
        3 => 1,
        _ => return None,
    };
    let seconds = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?;
    let millis = seconds
        .checked_mul(1000)?
        .checked_add(digits.checked_mul(scale)?)?;
    Some(millis)
}

fn parse_delay(rest: &str) -> i64 {
    let rest = rest.trim();
    let (sign, rest) = match rest.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, rest.strip_prefix('+').unwrap_or(rest)),
    };
    parse_time(rest.trim()).unwrap_or(0).saturating_mul(sign)
}

fn parse_custom_colors(rest: &str) -> CustomColors {
    let mut custom = CustomColors::default();
    let mut tokens = rest.split(',');
    custom.enabled = tokens
        .next()
        .is_some_and(|token| token.trim().eq_ignore_ascii_case("ON"));
    let mut color_at = 0;
    let mut in_colors = false;
    for token in tokens {
        let token = token.trim();
        if let Some(value) = token.strip_prefix("tridx:") {
            if let Ok(bits) = u32::from_str_radix(value.trim(), 16) {
                for (i, transparent) in custom.transparent.iter_mut().enumerate() {
                    *transparent = (bits >> (12 - 4 * i)) & 1 != 0;
                }
            }
        } else if let Some(value) = token.strip_prefix("colors:") {
            in_colors = true;
            for value in value.split_whitespace() {
                if color_at == custom.colors.len() {
                    break;
                }
                custom.colors[color_at] =
                    u32::from_str_radix(value.trim_start_matches("0x"), 16).unwrap_or(0);
                color_at += 1;
            }
        } else if in_colors && color_at < custom.colors.len() {
            custom.colors[color_at] =
                u32::from_str_radix(token.trim_start_matches("0x"), 16).unwrap_or(0);
            color_at += 1;
        }
    }
    custom
}

fn parse_size(rest: &str) -> Option<(u32, u32)> {
    let (width, height) = rest.trim().split_once(['x', 'X'])?;
    Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
}

fn parse_palette(rest: &str) -> [u32; 16] {
    let mut palette = [0u32; 16];
    let mut at = 0;
    for value in rest.split([',', ' ', '\t']) {
        if value.is_empty() {
            continue;
        }
        if at == palette.len() {
            break;
        }
        palette[at] = u32::from_str_radix(value.trim_start_matches("0x"), 16).unwrap_or(0);
        at += 1;
    }
    palette
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_header_delay_streams_and_sorts_entries() {
        let text = b"# VobSub index\nsize: 720x480\npalette: 00ff00, ff00ff\n\
            forced subs: OFF\nlangidx: 1\nid: en, index: 0\n\
            timestamp: 00:00:10:500, filepos: 000002000\n\
            timestamp: 00:00:05:250, filepos: 000001000\n\
            id: pt-BR, index: 1\nalt: Brazil\ndelay: 00:00:01:250\n\
            timestamp: 00:00:02:000, filepos: 000003000\n";
        let idx = Idx::parse(text).unwrap();
        assert_eq!(idx.size, Some((720, 480)));
        assert_eq!(idx.palette.unwrap()[0], 0x00ff00);
        assert_eq!(idx.palette.unwrap()[1], 0xff00ff);
        assert!(idx.custom_colors.is_none());
        assert_eq!(idx.langidx, Some(1));
        assert_eq!(idx.streams.len(), 2);
        assert_eq!(idx.streams[0].language, "en");
        assert_eq!(idx.streams[0].index, 0);
        assert_eq!(idx.streams[0].entries[0].pts_ms, 5250);
        assert_eq!(idx.streams[0].entries[0].filepos, 0x1000);
        assert_eq!(idx.streams[0].entries[1].pts_ms, 10500);
        assert_eq!(idx.streams[1].language, "pt-BR");
        assert_eq!(idx.streams[1].title.as_deref(), Some("Brazil"));
        // The delay line comes before this timestamp.
        assert_eq!(idx.streams[1].entries[0].pts_ms, 3250);
        assert_eq!(idx.delay_ms, 1250);
        assert!(idx.header.contains("size: 720x480"));
        assert!(idx.header.contains("forced subs: OFF"));
        assert_eq!(idx.creation_order, vec![0, 1]);
        assert_eq!(idx.default_stream().unwrap().language, "pt-BR");
        assert_eq!(idx.created_stream(0).unwrap().language, "en");
        assert!(!idx.header.contains("timestamp:"));
    }

    #[test]
    fn langidx_indexes_created_streams_not_id_lines() {
        // Hellboy-style header: id lines for tracks that have no timestamps
        // still exist in `streams`, but FFmpeg only creates a stream when the
        // first timestamp arrives, and `langidx` indexes that shorter list.
        let text = b"size: 720x480\n\
            id: en, index: 0\n\
            id: pt, index: 2\n\
            timestamp: 00:00:01:000, filepos: 000000000\n\
            id: es, index: 9\n\
            timestamp: 00:00:02:000, filepos: 000001000\n\
            langidx: 1\n";
        let idx = Idx::parse(text).unwrap();
        assert_eq!(idx.streams.len(), 3);
        assert_eq!(idx.creation_order, vec![1, 2]);
        assert_eq!(idx.created_stream(0).unwrap().index, 2);
        assert_eq!(idx.created_stream(1).unwrap().index, 9);
        assert_eq!(idx.default_stream().unwrap().index, 9);
        assert_eq!(idx.stream(0).unwrap().entries.len(), 0);
    }

    #[test]
    fn parses_custom_colors() {
        let text = b"custom colors: ON, tridx: 0100, colors: 000000, 444444, 888888, cccccc\n\
            id: en, index: 0\ntimestamp: 00:00:01:000, filepos: 0\n";
        let idx = Idx::parse(text).unwrap();
        let custom = idx.custom_colors.unwrap();
        assert!(custom.enabled);
        assert_eq!(custom.transparent, [false, true, false, false]);
        assert_eq!(custom.colors, [0x000000, 0x444444, 0x888888, 0xcccccc]);
    }

    #[test]
    fn malformed_timestamp_is_an_error() {
        let text = b"id: en, index: 0\ntimestamp: nonsense, filepos: 0\n";
        assert!(Idx::parse(text).is_err());
    }

    #[test]
    fn missing_filepos_is_an_error() {
        let text = b"id: en, index: 0\ntimestamp: 00:00:01:000\n";
        assert!(Idx::parse(text).is_err());
    }

    #[test]
    fn parses_codec_private_without_an_id_line() {
        let idx = Idx::parse(b"size: 1920x1080\npalette: 000000, ffffff\n").unwrap();
        assert_eq!(idx.size, Some((1920, 1080)));
        assert_eq!(idx.palette.unwrap()[1], 0xffffff);
        assert!(idx.streams.is_empty());
        assert_eq!(idx.header, "size: 1920x1080\npalette: 000000, ffffff\n");
    }
}
