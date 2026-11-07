//! Bounded AMF0 reader for FLV script tags.
//!
//! Only the subset FFmpeg's FLV demuxer accepts is decoded: numbers, booleans, strings,
//! objects, ECMA arrays, strict arrays, dates and the empty types. Everything is bounded by
//! the tag size, a nesting limit and a node limit so a corrupt tag cannot allocate without a
//! ceiling.

const MAX_DEPTH: usize = 16;
const MAX_NODES: usize = 100_000;
const MAX_STRING: usize = 1 << 20;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Number(f64),
    Bool(bool),
    String(String),
    Object(Vec<(String, Value)>),
    Array(Vec<Value>),
    Date(f64),
    Null,
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(fields) => fields
                .iter()
                .find_map(|(name, value)| (name == key).then_some(value)),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<f64> {
        match self {
            Value::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn numbers(&self) -> Option<Vec<f64>> {
        match self {
            Value::Array(values) => values.iter().map(Value::number).collect(),
            _ => None,
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    nodes: usize,
}

/// Parses one top-level script tag. Returns the script name (for example `onMetaData`) and
/// its value. Malformed input returns `None` instead of an error because script tags are
/// optional metadata in an otherwise playable file.
pub fn script(data: &[u8]) -> Option<(String, Value)> {
    let mut reader = Reader {
        data,
        at: 0,
        nodes: 0,
    };
    if reader.u8()? != 2 {
        return None;
    }
    let name = reader.string()?;
    let value = reader.value(0)?;
    Some((name, value))
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Option<&[u8]> {
        let end = self.at.checked_add(len)?;
        let bytes = self.data.get(self.at..end)?;
        self.at = end;
        Some(bytes)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn f64(&mut self) -> Option<f64> {
        let value = f64::from_be_bytes(self.take(8)?.try_into().ok()?);
        value.is_finite().then_some(value)
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u16()? as usize;
        if len > MAX_STRING {
            return None;
        }
        let bytes = self.take(len)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn key(&mut self) -> Option<String> {
        let len = self.u16()? as usize;
        if len == 0 {
            // An empty key closes an object or an ECMA array; the caller consumes the
            // following end marker itself.
            return Some(String::new());
        }
        if len > MAX_STRING {
            return None;
        }
        Some(String::from_utf8_lossy(self.take(len)?).into_owned())
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.nodes = self.nodes.checked_add(1)?;
        if self.nodes > MAX_NODES {
            return None;
        }
        Some(match self.u8()? {
            0x00 => Value::Number(self.f64()?),
            0x01 => Value::Bool(self.u8()? != 0),
            0x02 => Value::String(self.string()?),
            0x03 => {
                let mut fields = Vec::new();
                loop {
                    let name = self.key()?;
                    if name.is_empty() {
                        if self.u8()? != 0x09 {
                            return None;
                        }
                        break;
                    }
                    fields.push((name, self.value(depth + 1)?));
                }
                Value::Object(fields)
            }
            0x08 => {
                let _count = self.u32()?;
                let mut fields = Vec::new();
                loop {
                    let name = self.key()?;
                    if name.is_empty() {
                        if self.u8()? != 0x09 {
                            return None;
                        }
                        break;
                    }
                    fields.push((name, self.value(depth + 1)?));
                }
                Value::Object(fields)
            }
            0x0a => {
                let count = self.u32()? as usize;
                // Every array item needs at least one byte, so the tag size is the real
                // ceiling; a declared count that cannot fit is rejected cheaply.
                if count > self.data.len() {
                    return None;
                }
                let mut values = Vec::with_capacity(count.min(1024));
                for _ in 0..count {
                    values.push(self.value(depth + 1)?);
                }
                Value::Array(values)
            }
            0x0b => {
                let milliseconds = self.f64()?;
                let _timezone = self.u16()?;
                Value::Date(milliseconds)
            }
            0x05 | 0x06 | 0x0d => Value::Null,
            0x07 => {
                let _reference = self.u16()?;
                Value::Null
            }
            0x0c => {
                let len = self.u32()? as usize;
                if len > MAX_STRING {
                    return None;
                }
                Value::String(String::from_utf8_lossy(self.take(len)?).into_owned())
            }
            _ => return None,
        })
    }
}
