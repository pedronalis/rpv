//! Vorbis I residue decode for formats 0, 1 and 2.

use crate::bits::Bits;
use crate::setup::{Residue, Setup};
use rpv_core::{Error, Result};

/// Decodes one residue vector bundle into `buffers`, where `channels` lists the Vorbis channel
/// indices belonging to this submap in mapping order. Inactive channels still consume their
/// place in type 2 interleaving but their values are discarded by the caller.
pub fn decode(
    residue: &Residue,
    setup: &Setup,
    bits: &mut Bits,
    buffers: &mut [Vec<f32>],
    channels: &[usize],
    active: &[bool],
    half: usize,
) -> Result<()> {
    let channels_count = channels.len();
    if channels_count == 0 {
        return Ok(());
    }
    // Type 2 codes one interleaved vector across every channel of the submap, so its coded
    // length is `channels * n`, not `2 * n` (the two are the same only for stereo).
    let actual_size = if residue.residue_type == 2 {
        half.saturating_mul(channels_count)
    } else {
        half
    };
    let begin = residue.begin.min(actual_size);
    let end = residue.end.min(actual_size);
    if end <= begin {
        return Ok(());
    }
    let partitions = (end - begin) / residue.partition_size;
    if partitions == 0 {
        return Ok(());
    }
    let classcode = setup
        .codebooks
        .get(residue.classbook)
        .ok_or_else(|| Error::Invalid("Vorbis residue classbook missing".into()))?;
    let class_words = classcode.dimensions();
    if class_words == 0 {
        return Err(Error::Invalid("Vorbis residue classbook empty".into()));
    }
    let interleaved = residue.residue_type == 2 && channels_count != 1;
    if interleaved && !active.iter().any(|value| *value) {
        return Ok(());
    }
    let class_streams = if interleaved { 1 } else { channels_count };
    let mut classes = vec![vec![0usize; partitions]; class_streams];

    for pass in 0..8 {
        let mut partition = 0usize;
        while partition < partitions {
            if pass == 0 {
                for (stream, class_row) in classes.iter_mut().enumerate() {
                    let channel = if interleaved {
                        channels
                            .iter()
                            .position(|index| active[*index])
                            .unwrap_or(0)
                    } else {
                        stream
                    };
                    if !active[channels[channel]] {
                        continue;
                    }
                    let value = classcode.decode(bits)?;
                    let mut remaining = value;
                    for slot in (0..class_words).rev() {
                        let target = partition + slot;
                        if target < partitions {
                            class_row[target] = remaining % residue.classifications;
                        }
                        remaining /= residue.classifications;
                    }
                }
            }

            let mut consumed = 0usize;
            while consumed < class_words && partition < partitions {
                for (stream, class_row) in classes.iter().enumerate() {
                    let channel_index = if interleaved {
                        channels
                            .iter()
                            .position(|index| active[*index])
                            .unwrap_or(0)
                    } else {
                        stream
                    };
                    let channel = channels[channel_index];
                    if !interleaved && !active[channel] {
                        continue;
                    }
                    let class = class_row[partition];
                    let book_index = residue.books[class][pass];
                    if book_index < 0 {
                        continue;
                    }
                    let book = setup
                        .codebooks
                        .get(book_index as usize)
                        .ok_or_else(|| Error::Invalid("Vorbis residue codebook missing".into()))?;
                    let offset = begin + partition * residue.partition_size;
                    let step = residue.partition_size / book.dimensions();
                    if interleaved {
                        let mut channel_cursor = offset % channels_count;
                        let mut sample_cursor = offset / channels_count;
                        for _ in 0..step {
                            let entry = book.decode(bits)?;
                            let vector = book.vector(entry)?;
                            for component in vector {
                                if sample_cursor < half {
                                    let target = channels[channel_cursor];
                                    buffers[target][sample_cursor] += *component;
                                }
                                channel_cursor += 1;
                                if channel_cursor == channels_count {
                                    channel_cursor = 0;
                                    sample_cursor += 1;
                                }
                            }
                        }
                    } else if residue.residue_type == 0 {
                        for index in 0..step {
                            let entry = book.decode(bits)?;
                            let vector = book.vector(entry)?;
                            for (component, value) in vector.iter().enumerate() {
                                let target = offset + index + component * step;
                                if target < half {
                                    buffers[channel][target] += *value;
                                }
                            }
                        }
                    } else {
                        for index in 0..step {
                            let entry = book.decode(bits)?;
                            let vector = book.vector(entry)?;
                            for (component, value) in vector.iter().enumerate() {
                                let target = offset + index * book.dimensions() + component;
                                if target < half {
                                    buffers[channel][target] += *value;
                                }
                            }
                        }
                    }
                }
                partition += 1;
                consumed += 1;
            }
        }
    }
    Ok(())
}
