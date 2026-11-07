//! Vorbis I identification, comment and setup headers.

use crate::bits::{Bits, ilog};
use crate::codebook::Codebook;
use rpv_core::{Error, Result};

pub const MAX_CHANNELS: usize = 8;

#[derive(Clone, Debug)]
pub struct IdentHeader {
    pub version: u32,
    pub channels: u16,
    pub sample_rate: u32,
    pub bitrate_maximum: i32,
    pub bitrate_nominal: i32,
    pub bitrate_minimum: i32,
    pub blocksize: [usize; 2],
}

impl IdentHeader {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 30 || data[0] != 1 || &data[1..7] != b"vorbis" {
            return Err(Error::Invalid(
                "invalid Vorbis identification header".into(),
            ));
        }
        let version = u32::from_le_bytes(data[7..11].try_into().unwrap());
        if version != 0 {
            return Err(Error::Unsupported(format!("Vorbis version {version}")));
        }
        let channels = u16::from(data[11]);
        let sample_rate = u32::from_le_bytes(data[12..16].try_into().unwrap());
        let bitrate_maximum = i32::from_le_bytes(data[16..20].try_into().unwrap());
        let bitrate_nominal = i32::from_le_bytes(data[20..24].try_into().unwrap());
        let bitrate_minimum = i32::from_le_bytes(data[24..28].try_into().unwrap());
        let blocksize_0 = 1usize << (data[28] & 0x0f);
        let blocksize_1 = 1usize << (data[28] >> 4);
        if !(1..=MAX_CHANNELS as u16).contains(&channels) {
            return Err(Error::Unsupported(format!("Vorbis {channels} channels")));
        }
        if sample_rate == 0 {
            return Err(Error::Invalid("Vorbis without a sample rate".into()));
        }
        if !(64..=8192).contains(&blocksize_0)
            || !(64..=8192).contains(&blocksize_1)
            || blocksize_0 > blocksize_1
        {
            return Err(Error::Invalid("invalid Vorbis block sizes".into()));
        }
        if data[29] & 1 == 0 {
            return Err(Error::Invalid("invalid Vorbis framing bit".into()));
        }
        Ok(Self {
            version,
            channels,
            sample_rate,
            bitrate_maximum,
            bitrate_nominal,
            bitrate_minimum,
            blocksize: [blocksize_0, blocksize_1],
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Comments {
    pub vendor: String,
    pub comments: Vec<(String, String)>,
}

impl Comments {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 7 || data[0] != 3 || &data[1..7] != b"vorbis" {
            return Err(Error::Invalid("invalid Vorbis comment header".into()));
        }
        let mut at = 7usize;
        let vendor_len = read_u32(data, &mut at)? as usize;
        let vendor = read_string(data, &mut at, vendor_len)?;
        let count = read_u32(data, &mut at)? as usize;
        let mut comments = Vec::new();
        for _ in 0..count.min(1 << 20) {
            let len = read_u32(data, &mut at)? as usize;
            let text = read_string(data, &mut at, len)?;
            if let Some((key, value)) = text.split_once('=') {
                comments.push((key.to_ascii_lowercase(), value.to_string()));
            }
        }
        Ok(Self { vendor, comments })
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.comments
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

fn read_u32(data: &[u8], at: &mut usize) -> Result<u32> {
    let bytes = data
        .get(*at..*at + 4)
        .ok_or_else(|| Error::Invalid("truncated Vorbis comment header".into()))?;
    *at += 4;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_string(data: &[u8], at: &mut usize, len: usize) -> Result<String> {
    let bytes = data
        .get(*at..*at + len)
        .ok_or_else(|| Error::Invalid("truncated Vorbis comment header".into()))?;
    *at += len;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

#[derive(Clone, Debug)]
pub struct Floor0 {
    pub order: usize,
    pub rate: u32,
    pub bark_map_size: u32,
    pub amplitude_bits: u32,
    pub amplitude_offset: u32,
    pub books: Vec<usize>,
    /// Bark-domain map for each block size, with the terminating sentinel.
    pub maps: [Vec<usize>; 2],
}

#[derive(Clone, Debug)]
pub struct Floor1Class {
    pub dimensions: usize,
    pub subclasses: usize,
    pub masterbook: Option<usize>,
    pub books: Vec<Option<usize>>,
}

#[derive(Clone, Debug)]
pub struct Floor1 {
    pub partition_class: Vec<usize>,
    pub classes: Vec<Floor1Class>,
    pub multiplier: usize,
    pub x: Vec<u32>,
    pub sorted: Vec<usize>,
    /// For each point from 2 upwards, the lower and higher X neighbours.
    pub neighbors: Vec<(usize, usize)>,
}

#[derive(Clone, Debug)]
pub enum Floor {
    Type0(Floor0),
    Type1(Floor1),
}

#[derive(Clone, Debug)]
pub struct Residue {
    pub residue_type: u8,
    pub begin: usize,
    pub end: usize,
    pub partition_size: usize,
    pub classifications: usize,
    pub classbook: usize,
    pub books: Vec<[i16; 8]>,
}

#[derive(Clone, Debug, Default)]
pub struct Mapping {
    pub coupling: Vec<(usize, usize)>,
    pub mux: Vec<usize>,
    pub submap_floor: Vec<usize>,
    pub submap_residue: Vec<usize>,
}

#[derive(Clone, Debug)]
pub struct Mode {
    pub blockflag: bool,
    pub mapping: usize,
}

#[derive(Clone, Debug)]
pub struct Setup {
    pub codebooks: Vec<Codebook>,
    pub floors: Vec<Floor>,
    pub residues: Vec<Residue>,
    pub mappings: Vec<Mapping>,
    pub modes: Vec<Mode>,
}

impl Setup {
    pub fn parse(data: &[u8], channels: u16) -> Result<Self> {
        if data.len() < 7 || data[0] != 5 || &data[1..7] != b"vorbis" {
            return Err(Error::Invalid("invalid Vorbis setup header".into()));
        }
        let mut bits = Bits::new(&data[7..]);
        let channels = channels as usize;

        let codebook_count = bits.read(8)? as usize + 1;
        let mut codebooks = Vec::with_capacity(codebook_count);
        let mut total_entries = 0usize;
        let mut total_vectors = 0usize;
        for _ in 0..codebook_count {
            let book = Codebook::parse(&mut bits)?;
            total_entries = total_entries.saturating_add(book.entries());
            total_vectors = total_vectors.saturating_add(book.vector_values());
            if total_entries > 1 << 20 || total_vectors > 1 << 22 {
                return Err(Error::Invalid("Vorbis setup tables too large".into()));
            }
            codebooks.push(book);
        }

        let time_count = bits.read(6)? as usize + 1;
        for _ in 0..time_count {
            if bits.read(16)? != 0 {
                return Err(Error::Unsupported(
                    "Vorbis non-zero time domain transform".into(),
                ));
            }
        }

        let floor_count = bits.read(6)? as usize + 1;
        let mut floors = Vec::with_capacity(floor_count);
        for _ in 0..floor_count {
            let floor_type = bits.read(16)?;
            let floor = match floor_type {
                0 => Floor::Type0(parse_floor0(&mut bits, &codebooks)?),
                1 => Floor::Type1(parse_floor1(&mut bits, &codebooks)?),
                other => {
                    return Err(Error::Unsupported(format!("Vorbis floor type {other}")));
                }
            };
            floors.push(floor);
        }

        let residue_count = bits.read(6)? as usize + 1;
        let mut residues = Vec::with_capacity(residue_count);
        for _ in 0..residue_count {
            residues.push(parse_residue(&mut bits, &codebooks)?);
        }

        let mapping_count = bits.read(6)? as usize + 1;
        let mut mappings = Vec::with_capacity(mapping_count);
        for _ in 0..mapping_count {
            mappings.push(parse_mapping(&mut bits, channels, &floors, &residues)?);
        }

        let mode_count = bits.read(6)? as usize + 1;
        let mut modes = Vec::with_capacity(mode_count);
        for _ in 0..mode_count {
            let blockflag = bits.read_bit()?;
            let window_type = bits.read(16)?;
            let transform_type = bits.read(16)?;
            if window_type != 0 || transform_type != 0 {
                return Err(Error::Unsupported(
                    "Vorbis non-zero window or transform type".into(),
                ));
            }
            let mapping = bits.read(8)? as usize;
            if mapping >= mappings.len() {
                return Err(Error::Invalid("Vorbis mode mapping out of range".into()));
            }
            modes.push(Mode { blockflag, mapping });
        }
        if !bits.read_bit()? {
            return Err(Error::Invalid("Vorbis setup framing bit".into()));
        }

        Ok(Self {
            codebooks,
            floors,
            residues,
            mappings,
            modes,
        })
    }
}

fn parse_floor0(bits: &mut Bits, codebooks: &[Codebook]) -> Result<Floor0> {
    let order = bits.read(8)? as usize;
    let rate = bits.read(16)?;
    let bark_map_size = bits.read(16)?;
    let amplitude_bits = bits.read(6)?;
    let amplitude_offset = bits.read(8)?;
    let book_count = bits.read(4)? as usize + 1;
    if order == 0 || rate == 0 || bark_map_size == 0 {
        return Err(Error::Invalid("invalid Vorbis floor 0 header".into()));
    }
    let mut books = Vec::with_capacity(book_count);
    for _ in 0..book_count {
        let book = bits.read(8)? as usize;
        if book >= codebooks.len() {
            return Err(Error::Invalid(
                "Vorbis floor 0 codebook out of range".into(),
            ));
        }
        books.push(book);
    }
    let maps = [Vec::new(), Vec::new()];
    Ok(Floor0 {
        order,
        rate,
        bark_map_size,
        amplitude_bits,
        amplitude_offset,
        books,
        maps,
    })
}

/// Builds the bark-domain map once the block sizes are known.
pub fn build_floor0_maps(floor: &mut Floor0, blocksizes: [usize; 2]) {
    let bark = |x: f64| 13.1 * (0.00074 * x).atan() + 2.24 * (1.85e-8 * x * x).atan() + 1e-4 * x;
    let top = bark(floor.rate as f64 / 2.0);
    for (blockflag, size) in blocksizes.into_iter().enumerate() {
        let n = size / 2;
        let mut map = Vec::with_capacity(n + 1);
        for index in 0..n {
            let value = (bark((floor.rate as f64 * index as f64) / (2.0 * n as f64))
                * (floor.bark_map_size as f64 / top))
                .floor();
            map.push((value as usize).min(floor.bark_map_size as usize - 1));
        }
        map.push(usize::MAX);
        floor.maps[blockflag] = map;
    }
}

fn parse_floor1(bits: &mut Bits, codebooks: &[Codebook]) -> Result<Floor1> {
    let partition_count = bits.read(5)? as usize;
    let mut partition_class = Vec::with_capacity(partition_count);
    let mut maximum_class = None;
    for _ in 0..partition_count {
        let class = bits.read(4)? as usize;
        maximum_class = Some(maximum_class.map_or(class, |max: usize| max.max(class)));
        partition_class.push(class);
    }
    let mut classes = Vec::with_capacity(maximum_class.map_or(0, |max| max + 1));
    for _ in 0..maximum_class.map_or(0, |max| max + 1) {
        let dimensions = bits.read(3)? as usize + 1;
        let subclasses = bits.read(2)? as usize;
        let masterbook = if subclasses > 0 {
            let book = bits.read(8)? as usize;
            if book >= codebooks.len() {
                return Err(Error::Invalid(
                    "Vorbis floor 1 master codebook out of range".into(),
                ));
            }
            Some(book)
        } else {
            None
        };
        let mut books = Vec::with_capacity(1 << subclasses);
        for _ in 0..(1 << subclasses) {
            let book = bits.read(8)? as i32 - 1;
            if book >= 0 {
                if book as usize >= codebooks.len() {
                    return Err(Error::Invalid(
                        "Vorbis floor 1 codebook out of range".into(),
                    ));
                }
                books.push(Some(book as usize));
            } else {
                books.push(None);
            }
        }
        classes.push(Floor1Class {
            dimensions,
            subclasses,
            masterbook,
            books,
        });
    }
    let multiplier = bits.read(2)? as usize + 1;
    let rangebits = bits.read(4)?;
    let mut values = 2usize;
    for class in &partition_class {
        values += classes[*class].dimensions;
    }
    let mut x = Vec::with_capacity(values);
    x.push(0);
    x.push(1u32 << rangebits);
    for class in &partition_class {
        for _ in 0..classes[*class].dimensions {
            x.push(bits.read(rangebits)?);
        }
    }
    let sorted = sorted_order(&x);
    let mut neighbors = vec![(0, 0); values];
    for point in 2..values {
        let mut low = usize::MAX;
        let mut high = usize::MAX;
        let mut low_x = -1i64;
        let mut high_x = i64::MAX;
        for (index, value) in x[..point].iter().enumerate() {
            let value = *value as i64;
            if value > low_x && value < x[point] as i64 {
                low = index;
                low_x = value;
            }
            if value < high_x && value > x[point] as i64 {
                high = index;
                high_x = value;
            }
        }
        if low == usize::MAX || high == usize::MAX {
            return Err(Error::Invalid(format!(
                "invalid Vorbis floor 1 point {point} of {values} at x={}",
                x[point],
            )));
        }
        neighbors[point] = (low, high);
    }
    Ok(Floor1 {
        partition_class,
        classes,
        multiplier,
        x,
        sorted,
        neighbors,
    })
}

fn sorted_order(x: &[u32]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..x.len()).collect();
    order.sort_by_key(|index| (x[*index], *index));
    order
}

fn parse_residue(bits: &mut Bits, codebooks: &[Codebook]) -> Result<Residue> {
    let residue_type = bits.read(16)? as u8;
    if residue_type > 2 {
        return Err(Error::Unsupported(format!(
            "Vorbis residue type {residue_type}"
        )));
    }
    let begin = bits.read(24)? as usize;
    let end = bits.read(24)? as usize;
    let partition_size = bits.read(24)? as usize + 1;
    let classifications = bits.read(6)? as usize + 1;
    let classbook = bits.read(8)? as usize;
    if classbook >= codebooks.len() {
        return Err(Error::Invalid(
            "Vorbis residue classbook out of range".into(),
        ));
    }
    let class_dimensions = codebooks[classbook].dimensions();
    if class_dimensions == 0 {
        return Err(Error::Invalid(
            "Vorbis residue classbook without dimension".into(),
        ));
    }
    let mut cascades = Vec::with_capacity(classifications);
    for _ in 0..classifications {
        let low = bits.read(3)?;
        let flag = bits.read_bit()?;
        let high = if flag { bits.read(5)? } else { 0 };
        cascades.push((high << 3) | low);
    }
    let mut books = Vec::with_capacity(classifications);
    for cascade in cascades {
        let mut row = [-1i16; 8];
        for (pass, slot) in row.iter_mut().enumerate() {
            if cascade & (1 << pass) != 0 {
                let book = bits.read(8)? as usize;
                if book >= codebooks.len() || !codebooks[book].has_vectors() {
                    return Err(Error::Invalid(format!(
                        "Vorbis residue codebook {book} out of range or without vectors"
                    )));
                }
                *slot = book as i16;
            }
        }
        books.push(row);
    }
    if begin > end {
        return Err(Error::Invalid("Vorbis residue begin after end".into()));
    }
    Ok(Residue {
        residue_type,
        begin,
        end,
        partition_size,
        classifications,
        classbook,
        books,
    })
}

fn parse_mapping(
    bits: &mut Bits,
    channels: usize,
    floors: &[Floor],
    residues: &[Residue],
) -> Result<Mapping> {
    if bits.read(16)? != 0 {
        return Err(Error::Unsupported("Vorbis mapping type".into()));
    }
    let submaps = if bits.read_bit()? {
        bits.read(4)? as usize + 1
    } else {
        1
    };
    let coupling_count = if bits.read_bit()? {
        bits.read(8)? as usize + 1
    } else {
        0
    };
    let mut coupling = Vec::with_capacity(coupling_count);
    let channel_bits = ilog((channels - 1) as u32);
    for _ in 0..coupling_count {
        let magnitude = bits.read(channel_bits)? as usize;
        let angle = bits.read(channel_bits)? as usize;
        if magnitude == angle || magnitude >= channels || angle >= channels {
            return Err(Error::Invalid("invalid Vorbis channel coupling".into()));
        }
        coupling.push((magnitude, angle));
    }
    if bits.read(2)? != 0 {
        return Err(Error::Invalid("Vorbis mapping reserved bits set".into()));
    }
    let mut mux = vec![0usize; channels];
    if submaps > 1 {
        for slot in &mut mux {
            let submap = bits.read(4)? as usize;
            if submap >= submaps {
                return Err(Error::Invalid("Vorbis mux out of range".into()));
            }
            *slot = submap;
        }
    }
    let mut submap_floor = Vec::with_capacity(submaps);
    let mut submap_residue = Vec::with_capacity(submaps);
    for _ in 0..submaps {
        if bits.read(8)? != 0 {
            return Err(Error::Invalid("Vorbis submap reserved byte set".into()));
        }
        let floor = bits.read(8)? as usize;
        let residue = bits.read(8)? as usize;
        if floor >= floors.len() || residue >= residues.len() {
            return Err(Error::Invalid(format!(
                "Vorbis submap floor {floor}/{} or residue {residue}/{} out of range",
                floors.len(),
                residues.len()
            )));
        }
        submap_floor.push(floor);
        submap_residue.push(residue);
    }
    Ok(Mapping {
        coupling,
        mux,
        submap_floor,
        submap_residue,
    })
}
